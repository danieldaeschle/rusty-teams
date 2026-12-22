use chatsvc::{Attendee, CalendarEvent, Repeat, Reply, ResponseType, ShowAs};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike, Utc};
use gpui_kit::Context;
use tokio::sync::oneshot;

use super::agenda::demo_join_url;
use super::week::same_source_event;
use crate::app_state::AppState;
use crate::runtime;

const AGENDA_KEYS: [&str; 4] = ["body", "bodyContent", "bodyContentType", "bodyPreview"];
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
}

pub fn default_window(now: DateTime<Utc>, zone: &impl TimeZone) -> (NaiveDateTime, NaiveDateTime) {
    let local = now.with_timezone(zone).naive_local();
    let past_half_hour = i64::from(local.minute()) % HALF_HOUR_MINUTES;
    let start = local
        .with_second(0)
        .and_then(|time| time.with_nanosecond(0))
        .unwrap_or(local)
        - Duration::minutes(past_half_hour)
        + Duration::minutes(HALF_HOUR_MINUTES);
    (start, start + Duration::minutes(DEFAULT_LENGTH_MINUTES))
}

fn utc_of(zone: &impl TimeZone, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    zone.from_local_datetime(&date.and_time(time))
        .earliest()
        .map(|moment| moment.with_timezone(&Utc))
}

#[derive(Debug, Clone)]
pub struct FormValues {
    pub subject: String,
    pub date: Option<NaiveDate>,
    pub start: NaiveTime,
    pub end: NaiveTime,
    pub repeat: Repeat,
    pub details: String,
    pub show_as: ShowAs,
    pub people: Vec<Invitee>,
}

pub fn draft_from_form(
    values: FormValues,
    zone: &impl TimeZone,
    time_zone_name: Option<String>,
) -> Result<MeetingDraft, String> {
    let subject = values.subject.trim();
    if subject.is_empty() {
        return Err(app_base::ui_locale::tr("calls.meeting.err_title"));
    }
    let date = values
        .date
        .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_date"))?;
    let start = utc_of(zone, date, values.start)
        .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_start"))?;
    let end = utc_of(zone, date, values.end)
        .ok_or_else(|| app_base::ui_locale::tr("calls.meeting.err_end"))?;
    if end <= start {
        return Err(app_base::ui_locale::tr("calls.meeting.err_order"));
    }
    // The event goes out as wall-clock time in the mailbox zone. When the computer is in
    // another zone, the typed time has to be moved into that zone first, or the meeting
    // lands hours off (#882).
    let in_mailbox_zone = |moment: DateTime<Utc>| {
        let name = time_zone_name.as_deref()?;
        teams_core::local_time(name, moment)
            .map(|local| local.naive_local())
            // IANA names and Windows zones the table above does not list.
            .or_else(|| {
                chatsvc::ical::resolve_tzid(name)
                    .map(|zone| moment.with_timezone(&zone).naive_local())
            })
    };
    let local_start = in_mailbox_zone(start).unwrap_or(date.and_time(values.start));
    let local_end = in_mailbox_zone(end).unwrap_or(date.and_time(values.end));
    Ok(MeetingDraft {
        subject: subject.to_owned(),
        start,
        end,
        local_start,
        local_end,
        day_shift: (local_start.date() - date).num_days(),
        time_zone_name,
        repeat: values.repeat,
        details: values.details.trim().to_owned(),
        show_as: values.show_as,
        people: values.people,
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
        all_day: false,
        cancelled: false,
        online: true,
        join_url: Some(demo_join_url("demo-new")),
        thread_id: None,
        organizer_name: Some(app_base::ui_locale::tr("common.you")),
        organizer_address: None,
        ical_uid: None,
        show_as: draft.show_as,
        dial_in: None,
        response: ResponseType::Organizer,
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
            this.update(cx, |state, _| {
                state.own_time_zone_requested = time_zone_name.is_some();
                state.own_time_zone = time_zone_name;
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
        if self.mode.read_only {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.meeting.err_read_only")));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        let accounts = store::load_calendar_accounts(&self.store);
        let (teams_account, store) = (self.account.clone(), self.store.clone());
        let created = runtime::spawn(async move {
            super::meeting_create::create_across_targets(
                launcher,
                draft,
                accounts,
                teams_account,
                store,
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = created
                .await
                .unwrap_or_else(|_| Err(app_base::ui_locale::tr("calls.meeting.err_cancelled")));
            if let Ok(created) = &outcome {
                this.update(cx, |state, cx| {
                    state.refresh_calendar(cx);
                    if let Some(warning) = &created.warning {
                        state.raise_notice(warning.clone(), None, cx);
                    }
                })
                .ok();
            }
            let _ = sender.send(outcome.map(|_| ()));
        })
        .detach();
        receiver
    }

    pub fn toggle_rsvp_send_response(&mut self, cx: &mut Context<Self>) {
        self.rsvp_send_response = !self.rsvp_send_response;
        cx.notify();
    }

    fn set_event_response(&mut self, selected: &CalendarEvent, response: ResponseType) {
        for event in self
            .calendar_events
            .iter_mut()
            .chain(self.calendar_week.events.iter_mut())
            .chain(self.calendar_week.source_events.iter_mut())
            .chain(self.calendar_week.restored_events.iter_mut())
            .filter(|event| same_source_event(event, selected))
        {
            event.response = response;
        }
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        self.save_calendar_cache();
    }

    fn remove_calendar_event(&mut self, selected: &CalendarEvent) {
        self.calendar_week
            .events
            .retain(|event| !same_source_event(event, selected));
        self.calendar_events
            .retain(|event| !same_source_event(event, selected));
        self.calendar_week
            .source_events
            .retain(|event| !same_source_event(event, selected));
        self.calendar_week
            .restored_events
            .retain(|event| !same_source_event(event, selected));
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        self.save_calendar_cache();
    }

    fn restore_calendar_event(&mut self, event: CalendarEvent) {
        if !self
            .calendar_week
            .events
            .iter()
            .any(|existing| same_source_event(existing, &event))
        {
            self.calendar_week.events.push(event.clone());
            if !self
                .calendar_week
                .source_events
                .iter()
                .chain(self.calendar_week.restored_events.iter())
                .any(|existing| same_source_event(existing, &event))
            {
                self.calendar_week.source_events.push(event.clone());
            }
            self.calendar_week
                .events
                .sort_by_key(|item| (item.start, item.end));
            self.save_calendar_cache();
        }
        if !self
            .calendar_events
            .iter()
            .any(|existing| same_source_event(existing, &event))
        {
            self.calendar_events.push(event);
            self.calendar_events
                .sort_by_key(|item| (item.start, item.end));
        }
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
    }

    pub fn delete_calendar_event(&mut self, event_key: &str, cx: &mut Context<Self>) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("calls.notice.read_only"), None, cx);
            return;
        }
        let Some(event) = self
            .calendar_events
            .iter()
            .chain(&self.calendar_week.events)
            .find(|event| event.object_id == event_key)
            .cloned()
        else {
            return;
        };
        let snapshot = event.clone();
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let source = event.source;
        let account_id = event.account_id.clone();
        let calendar_id = event.calendar_id.clone();
        let series = event.series;
        let occurrence_start = event.start;
        self.remove_calendar_event(&snapshot);
        cx.emit(crate::app_state::AppEvent::CallHistory);
        cx.notify();
        let launcher = self.call_launcher.clone().filter(|_| !self.mode.demo);
        let Some(launcher) = launcher else {
            return;
        };
        let send_updates = self.rsvp_send_response;
        let store = self.store.clone();
        let teams_account = self.account.clone();
        let deleted = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                match source {
                    chatsvc::CalendarSource::Outlook => {
                        launcher
                            .delete_calendar_event(&event_id, ical_uid.as_deref())
                            .await
                    }
                    chatsvc::CalendarSource::Google => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "Google account missing".to_owned())?;
                        let calendar = calendar_id.unwrap_or_else(|| "primary".to_owned());
                        let result = crate::google_calendar_sync::delete_google_event(
                            &teams_account,
                            &store,
                            &mut accounts,
                            &account,
                            &calendar,
                            &event_id,
                            send_updates,
                        )
                        .await;
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result.map_err(|error| crate::google_calendar_sync::localize_error(&error))
                    }
                    chatsvc::CalendarSource::CalDav => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "CalDAV account missing".to_owned())?;
                        let result = crate::caldav_sync::delete_caldav_event(
                            &mut accounts,
                            &account,
                            &event_id,
                            series,
                            occurrence_start,
                        )
                        .await;
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result
                    }
                    chatsvc::CalendarSource::Ics => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_ics_delete"))
                    }
                    chatsvc::CalendarSource::OutlookOther => Err(app_base::ui_locale::tr(
                        "calls.meeting.err_other_outlook_delete",
                    )),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let ok = deleted.await.is_ok_and(|result| result.is_ok());
            this.update(cx, |state, cx| {
                if ok {
                    // refresh_calendar nudges agenda poll + reloads the week grid.
                    state.refresh_calendar(cx);
                    return;
                }
                state.restore_calendar_event(snapshot);
                cx.emit(crate::app_state::AppEvent::CallHistory);
                state.raise_notice(
                    app_base::ui_locale::tr("calls.notice.delete_failed"),
                    None,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    pub fn request_calendar_event_peek(&mut self, event: CalendarEvent, cx: &mut Context<Self>) {
        // A card the user opens wins over one still waiting from Activity.
        self.calendar_week.drop_peek_target();
        self.calendar_event_peek_request = Some(event);
        cx.emit(crate::app_state::AppEvent::CalendarEventPeek);
        cx.notify();
    }

    pub fn take_calendar_event_peek_request(&mut self) -> Option<CalendarEvent> {
        self.calendar_event_peek_request.take()
    }

    pub fn apply_calendar_event_details(
        &mut self,
        event_key: &str,
        details: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        for event in self
            .calendar_week
            .events
            .iter_mut()
            .chain(self.calendar_week.source_events.iter_mut())
            .chain(self.calendar_week.restored_events.iter_mut())
            .chain(self.calendar_events.iter_mut())
        {
            if event.object_id == event_key {
                chatsvc::apply_event_details(event, details);
            }
        }
        self.meeting_toasts.recheck();
        cx.emit(crate::app_state::AppEvent::CallHistory);
        cx.notify();
    }

    pub fn enrich_calendar_event(&mut self, event_key: &str, cx: &mut Context<Self>) {
        let Some(event) = self
            .calendar_events
            .iter()
            .chain(&self.calendar_week.events)
            .find(|event| event.object_id == event_key)
            .cloned()
        else {
            return;
        };
        if event.source != chatsvc::CalendarSource::Outlook {
            return;
        }
        let launcher = self.call_launcher.clone().filter(|_| !self.mode.demo);
        let Some(launcher) = launcher else {
            return;
        };
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let fetched = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                launcher
                    .calendar_event_details(&event_id, ical_uid.as_deref())
                    .await
            }
        });
        cx.spawn(async move |this, cx| {
            let details = match fetched.await {
                Ok(Ok(details)) => details,
                Ok(Err(error)) => {
                    crate::diagnostics::record(format!(
                        "calendar peek: details failed for {event_id}: {error}"
                    ));
                    return;
                }
                Err(_) => {
                    crate::diagnostics::record(format!(
                        "calendar peek: details task join failed for {event_id}"
                    ));
                    return;
                }
            };
            let preview_chars = details
                .get("bodyPreview")
                .and_then(|value| value.as_str())
                .map(str::len)
                .or_else(|| {
                    details
                        .pointer("/body/content")
                        .and_then(|value| value.as_str())
                        .map(str::len)
                })
                .or_else(|| {
                    details
                        .get("bodyContent")
                        .and_then(|value| value.as_str())
                        .map(str::len)
                })
                .unwrap_or(0);
            crate::diagnostics::record(format!(
                "calendar peek: details ok for {event_id}, preview_chars={preview_chars}"
            ));
            this.update(cx, |state, cx| {
                state.apply_calendar_event_details(&event_id, &details, cx);
            })
            .ok();
            // Series occurrences often ship empty body/bodyPreview; pull the master agenda.
            let master_id = this
                .update(cx, |state, _| {
                    state
                        .calendar_week
                        .events
                        .iter()
                        .chain(state.calendar_events.iter())
                        .find(|event| event.object_id == event_id)
                        .and_then(|event| {
                            event
                                .body_html
                                .is_none()
                                .then(|| event.series_master_id.clone())
                                .flatten()
                        })
                })
                .ok()
                .flatten();
            let Some(master_id) = master_id else {
                return;
            };
            let Some(launcher) = this
                .update(cx, |state, _| state.call_launcher.clone())
                .ok()
                .flatten()
            else {
                return;
            };
            let master =
                runtime::spawn(
                    async move { launcher.calendar_event_details(&master_id, None).await },
                );
            let Ok(Ok(master_details)) = master.await else {
                return;
            };
            let master_agenda: serde_json::Value = AGENDA_KEYS
                .iter()
                .filter_map(|key| Some(((*key).to_owned(), master_details.get(*key)?.clone())))
                .collect::<serde_json::Map<_, _>>()
                .into();
            this.update(cx, |state, cx| {
                state.apply_calendar_event_details(&event_id, &master_agenda, cx);
            })
            .ok();
        })
        .detach();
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

    pub fn respond_to_event(
        &mut self,
        event_key: &str,
        reply: Reply,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.response_failed"),
                None,
                cx,
            );
            return;
        }
        let Some(event) = self
            .calendar_events
            .iter()
            .chain(&self.calendar_week.events)
            .find(|event| event.object_id == event_key)
            .cloned()
        else {
            return;
        };
        let previous = event.response;
        let (event_id, ical_uid) = (event.object_id.clone(), event.ical_uid.clone());
        let source = event.source;
        let account_id = event.account_id.clone();
        let calendar_id = event.calendar_id.clone();
        self.set_event_response(&event, response_for(reply));
        cx.emit(crate::app_state::AppEvent::CallHistory);
        cx.notify();
        let launcher = self.call_launcher.clone().filter(|_| !self.mode.demo);
        let Some(launcher) = launcher else {
            return;
        };
        let send_response = self.rsvp_send_response;
        let comment = comment.to_owned();
        let store = self.store.clone();
        let teams_account = self.account.clone();
        let answered = runtime::spawn({
            let event_id = event_id.clone();
            async move {
                match source {
                    chatsvc::CalendarSource::Outlook => {
                        launcher
                            .respond_to_event(
                                &event_id,
                                ical_uid.as_deref(),
                                reply,
                                send_response,
                                &comment,
                            )
                            .await
                    }
                    chatsvc::CalendarSource::Google => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "Google account missing".to_owned())?;
                        let calendar = calendar_id.unwrap_or_else(|| "primary".to_owned());
                        let result = crate::google_calendar_sync::respond_google_event(
                            &teams_account,
                            &store,
                            &mut accounts,
                            &account,
                            &calendar,
                            &event_id,
                            reply,
                            send_response,
                        )
                        .await;
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result.map_err(|error| crate::google_calendar_sync::localize_error(&error))
                    }
                    chatsvc::CalendarSource::CalDav => {
                        let mut accounts = store::load_calendar_accounts(&store);
                        let account =
                            account_id.ok_or_else(|| "CalDAV account missing".to_owned())?;
                        let href = chatsvc::href_from_object_id(&event_id).to_owned();
                        let result = crate::caldav_sync::respond_caldav_event(
                            &mut accounts,
                            &account,
                            &href,
                            reply,
                        )
                        .await
                        .map(|_| ());
                        let _ = store::save_calendar_accounts(&store, &accounts);
                        result
                    }
                    chatsvc::CalendarSource::Ics => {
                        Err(app_base::ui_locale::tr("calls.meeting.err_ics_rsvp"))
                    }
                    chatsvc::CalendarSource::OutlookOther => Err(app_base::ui_locale::tr(
                        "calls.meeting.err_other_outlook_rsvp",
                    )),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let sent = answered.await.is_ok_and(|result| result.is_ok());
            this.update(cx, |state, cx| {
                if sent {
                    state.refresh_calendar(cx);
                    return;
                }
                state.set_event_response(&event, previous);
                cx.emit(crate::app_state::AppEvent::CallHistory);
                state.raise_notice(
                    app_base::ui_locale::tr("calls.notice.response_failed"),
                    None,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn utc(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 13, hour, minute, second)
            .unwrap()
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
    fn optimistic_calendar_edits_match_the_selected_provider_occurrence() {
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, crate::app_state::Mode::default());
        let selected = CalendarEvent {
            object_id: "same-id".into(),
            source: chatsvc::CalendarSource::Google,
            account_id: Some("account-a".into()),
            calendar_id: Some("calendar".into()),
            start: utc(10, 0, 0),
            response: ResponseType::NotResponded,
            ..Default::default()
        };
        let other = CalendarEvent {
            account_id: Some("account-b".into()),
            ..selected.clone()
        };
        state.calendar_events = vec![selected.clone()];
        state.calendar_week.events = vec![other.clone()];
        state.calendar_week.source_events = vec![selected.clone(), other.clone()];

        state.set_event_response(&selected, ResponseType::Accepted);
        assert_eq!(state.calendar_events[0].response, ResponseType::Accepted);
        assert_eq!(state.calendar_week.events[0], other);
        assert_eq!(state.calendar_week.source_events[1], other);

        state.remove_calendar_event(&selected);
        assert!(state.calendar_events.is_empty());
        assert_eq!(state.calendar_week.events, [other.clone()]);
        assert_eq!(state.calendar_week.source_events, [other.clone()]);
        state.restore_calendar_event(selected.clone());
        assert!(state.calendar_week.events.contains(&other));
        assert!(state.calendar_week.source_events.contains(&selected));
        assert!(state.calendar_week.source_events.contains(&other));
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
    fn the_form_turns_local_times_into_utc() {
        let draft = draft_from_form(
            FormValues {
                subject: " Planning ".into(),
                date: day(),
                start: time(11, 0),
                end: time(11, 30),
                repeat: Repeat::Weekly,
                details: "  Agenda  ".into(),
                show_as: ShowAs::OutOfOffice,
                people: Vec::new(),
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
        assert_eq!(draft.repeat, Repeat::Weekly);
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
    fn a_computer_in_another_zone_than_the_mailbox_keeps_the_typed_moment() {
        let pacific = FixedOffset::west_opt(7 * 3600).unwrap();
        let draft = draft_from_form(
            FormValues {
                subject: "Planning".into(),
                date: day(),
                start: time(11, 0),
                end: time(11, 30),
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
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
                end: time(20, 30),
                repeat: Repeat::Weekly,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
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
            repeat: draft.repeat,
            details: draft.details,
            show_as: draft.show_as,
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
                end: time(20, 15),
                repeat: Repeat::Weekdays,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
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
            repeat: draft.repeat,
            details: draft.details,
            show_as: draft.show_as,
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
                end: time(11, 30),
                repeat: Repeat::Weekly,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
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
                end: time(11, 30),
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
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
                end,
                repeat: Repeat::Never,
                details: String::new(),
                show_as: ShowAs::Busy,
                people: Vec::new(),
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
