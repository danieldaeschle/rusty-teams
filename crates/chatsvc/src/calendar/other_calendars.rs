//! The mailbox's other calendars (holidays, shared, secondary) and the Microsoft 365 group
//! calendars, read through Graph. The Teams middle tier only serves the default calendar.

use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc};
use serde_json::Value;
use session::{GRAPH, Request, Scope};

use super::schedule::CALENDARS_SCOPE;
use super::{
    Calendar, CalendarEvent, CalendarSource, all_day_date, attendees_from_entry, body_html_text,
    body_preview_text, event_type, is_series_master, last_modified, location_text,
    response_counts_from_attendees, sensitivity, series_flag, series_master_id, text, time_zone,
};
use crate::cards::CardTransport;
use crate::error::{Error, Result};
use crate::messages::encode;

const QUERY_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";
const GRAPH_READ_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.f";
const UTC_PREFERENCE: &str = "outlook.timezone=\"UTC\"";
const GROUPS_SCOPE: &str = "Group.Read.All";
/// A colleague's calendar shared into the mailbox.
const SHARED_SCOPE: &str = "Calendars.Read.Shared";
const MAX_PAGES: usize = 20;
/// Calendar views asked for at once. A user is in a group for every team, and Graph answers
/// a burst of requests with 429.
const MAX_PARALLEL: usize = 4;

/// The token has no consent for the scope, or Graph refuses the calendar. Asking again gives
/// the same answer, so the caller leaves the calendar out without an error banner.
pub fn missing_permission(error: &Error) -> bool {
    match error {
        Error::Session(session::Error::Api { status, .. }) => matches!(status, 401 | 403),
        // The Teams web app has no grant for the scope at all.
        Error::Session(session::Error::LoginRequired(reason)) => reason.contains("not granted"),
        Error::Session(session::Error::NoFreshToken { detail, .. }) => {
            let detail = detail.to_ascii_lowercase();
            // "not granted" comes here too when the tab was reloading while the token was asked.
            // The session asks every app in `App::ALL`, which holds only Teams today, so this
            // is the one app refusing. If a second app joins, it should count only when all
            // apps refused.
            [
                "consent",
                "invalid_scope",
                "aadsts65001",
                "aadsts70011",
                "not granted",
            ]
            .iter()
            .any(|mark| detail.contains(mark))
        }
        _ => false,
    }
}

/// A calendar other than the default one, as Graph lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherCalendar {
    /// Graph calendar id, or the group id for a group calendar.
    pub id: String,
    pub name: String,
    /// A Microsoft 365 group calendar (Outlook lists it under "Groups").
    pub group: bool,
    /// The user's own calendar, such as a holiday or birthday calendar. Not a colleague's
    /// shared calendar and not a group.
    pub owned: bool,
}

fn owner_address(entry: &Value) -> Option<&str> {
    entry
        .pointer("/owner/address")
        .and_then(Value::as_str)
        .filter(|address| !address.is_empty())
}

/// The mailbox calendars without the default one, which the Teams view already shows. A
/// calendar is the user's own when its owner is the default calendar's owner.
pub fn parse_mailbox_calendars(body: &Value) -> Vec<OtherCalendar> {
    let me = entries(body)
        .find(|entry| {
            entry
                .get("isDefaultCalendar")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .and_then(owner_address);
    entries(body)
        .filter(|entry| {
            !entry
                .get("isDefaultCalendar")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            Some(OtherCalendar {
                id: text(entry, "id")?,
                name: text(entry, "name").unwrap_or_default(),
                group: false,
                owned: match (me, owner_address(entry)) {
                    (Some(me), Some(owner)) => owner.eq_ignore_ascii_case(me),
                    _ => true,
                },
            })
        })
        .collect()
}

/// Microsoft 365 groups only: security and distribution groups have no calendar.
pub fn parse_group_calendars(body: &Value) -> Vec<OtherCalendar> {
    entries(body)
        .filter(|entry| {
            entry
                .get("groupTypes")
                .and_then(Value::as_array)
                .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("Unified")))
        })
        .filter_map(|entry| {
            Some(OtherCalendar {
                id: text(entry, "id")?,
                name: text(entry, "displayName").unwrap_or_default(),
                group: true,
                owned: false,
            })
        })
        .collect()
}

/// Events of a Graph `calendarView` page, asked for in UTC. `computer_zone` places the all-day
/// events that do not name their own zone.
pub fn parse_graph_events(body: &Value, computer_zone: &impl TimeZone) -> Vec<CalendarEvent> {
    entries(body)
        .filter_map(|entry| parse_graph_event(entry, computer_zone))
        .collect()
}

fn entries(body: &Value) -> impl Iterator<Item = &Value> {
    body.get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn graph_time(value: &Value) -> Option<DateTime<Utc>> {
    let text = value.get("dateTime")?.as_str()?;
    NaiveDateTime::parse_from_str(text, GRAPH_READ_FORMAT)
        .ok()
        .map(|time| time.and_utc())
}

/// Graph moves an all-day event into the asked time zone, so an Italian holiday starts at 23:00
/// UTC the day before. It is kept as midnight UTC of its own days, as Google all-day events are.
fn on_its_own_days(event: CalendarEvent, computer_zone: &impl TimeZone) -> CalendarEvent {
    let day_start = |midnight| {
        all_day_date(&event, midnight, computer_zone)
            .and_time(NaiveTime::MIN)
            .and_utc()
    };
    let start = day_start(event.start);
    let end = day_start(event.end).max(start + Duration::days(1));
    CalendarEvent {
        start,
        end,
        ..event
    }
}

fn graph_response(entry: &Value) -> super::ResponseType {
    use super::ResponseType;
    match entry
        .pointer("/responseStatus/response")
        .and_then(Value::as_str)
    {
        Some("organizer") => ResponseType::Organizer,
        Some("accepted") => ResponseType::Accepted,
        Some("tentativelyAccepted") => ResponseType::Tentative,
        Some("declined") => ResponseType::Declined,
        _ => ResponseType::NotResponded,
    }
}

fn graph_show_as(entry: &Value) -> super::ShowAs {
    use super::ShowAs;
    match entry.get("showAs").and_then(Value::as_str) {
        Some("free") => ShowAs::Free,
        Some("tentative") => ShowAs::Tentative,
        Some("oof") => ShowAs::OutOfOffice,
        Some("workingElsewhere") => ShowAs::WorkingElsewhere,
        _ => ShowAs::Busy,
    }
}

fn parse_graph_event(entry: &Value, computer_zone: &impl TimeZone) -> Option<CalendarEvent> {
    let all_day = entry
        .get("isAllDay")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let join_url = entry
        .pointer("/onlineMeeting/joinUrl")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    let event = CalendarEvent {
        object_id: text(entry, "id")?,
        subject: text(entry, "subject").unwrap_or_default(),
        start: graph_time(entry.get("start")?)?,
        end: graph_time(entry.get("end")?)?,
        all_day,
        cancelled: entry
            .get("isCancelled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        online: entry
            .get("isOnlineMeeting")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || join_url.is_some(),
        join_url,
        organizer_name: entry
            .pointer("/organizer/emailAddress/name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        organizer_address: entry
            .pointer("/organizer/emailAddress/address")
            .and_then(Value::as_str)
            .filter(|address| !address.is_empty())
            .map(str::to_owned),
        ical_uid: text(entry, "iCalUId"),
        event_type: event_type(entry),
        is_series_master: is_series_master(entry),
        last_modified: last_modified(entry),
        time_zone: time_zone(entry),
        sensitivity: sensitivity(entry),
        response: graph_response(entry),
        show_as: graph_show_as(entry),
        source: CalendarSource::OutlookOther,
        sources: vec![CalendarSource::OutlookOther],
        location: location_text(entry),
        body_preview: body_preview_text(entry),
        body_html: body_html_text(entry),
        series: series_flag(entry),
        series_master_id: series_master_id(entry),
        response_counts: response_counts_from_attendees(entry),
        attendees: attendees_from_entry(entry),
        web_link: text(entry, "webLink"),
        ..CalendarEvent::default()
    };
    Some(if all_day {
        on_its_own_days(event, computer_zone)
    } else {
        event
    })
}

fn calendar_view_url(calendar: &OtherCalendar, start: DateTime<Utc>, end: DateTime<Utc>) -> String {
    let base = if calendar.group {
        format!(
            "{GRAPH}/v1.0/groups/{}/calendar/calendarView",
            encode(&calendar.id)
        )
    } else {
        format!(
            "{GRAPH}/v1.0/me/calendars/{}/calendarView",
            encode(&calendar.id)
        )
    };
    format!(
        "{base}?startDateTime={}&endDateTime={}&$orderby=start/dateTime&$top=100",
        start.format(QUERY_TIME_FORMAT),
        end.format(QUERY_TIME_FORMAT)
    )
}

impl<T: CardTransport> Calendar<T> {
    /// The mailbox calendars other than the default one.
    pub async fn mailbox_calendars(&self) -> Result<Vec<OtherCalendar>> {
        let url =
            format!("{GRAPH}/v1.0/me/calendars?$select=id,name,isDefaultCalendar,owner&$top=100");
        let mut found = Vec::new();
        self.graph_pages(url, CALENDARS_SCOPE, |body| {
            found.extend(parse_mailbox_calendars(body))
        })
        .await?;
        Ok(found)
    }

    /// The Microsoft 365 groups the user belongs to. Each has a group calendar.
    pub async fn group_calendars(&self) -> Result<Vec<OtherCalendar>> {
        let url = format!(
            "{GRAPH}/v1.0/me/memberOf/microsoft.graph.group?$select=id,displayName,groupTypes&$top=100"
        );
        let mut found = Vec::new();
        self.graph_pages(url, GROUPS_SCOPE, |body| {
            found.extend(parse_group_calendars(body))
        })
        .await?;
        found.sort_by_key(|calendar| calendar.name.to_lowercase());
        Ok(found)
    }

    /// The events of one other calendar between `start` and `end`.
    pub async fn other_calendar_view(
        &self,
        calendar: &OtherCalendar,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<CalendarEvent>> {
        let scope = if calendar.group {
            GROUPS_SCOPE
        } else if calendar.owned {
            CALENDARS_SCOPE
        } else {
            SHARED_SCOPE
        };
        let mut events = Vec::new();
        self.graph_pages(calendar_view_url(calendar, start, end), scope, |body| {
            events.extend(parse_graph_events(body, &Local))
        })
        .await?;
        for event in &mut events {
            event.account_id = Some(if calendar.group { "group" } else { "mailbox" }.to_owned());
            event.calendar_id = Some(calendar.id.clone());
            event.calendar_name = Some(calendar.name.clone());
        }
        events.sort_by_key(|event| (event.start, event.end));
        Ok(events)
    }

    /// The events of several calendars, `MAX_PARALLEL` calendars at a time. One result
    /// per calendar, in the same order.
    pub async fn other_calendar_views(
        &self,
        calendars: &[OtherCalendar],
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<Result<Vec<CalendarEvent>>> {
        let mut results = Vec::with_capacity(calendars.len());
        for batch in calendars.chunks(MAX_PARALLEL) {
            results.extend(
                futures_util::future::join_all(
                    batch
                        .iter()
                        .map(|calendar| self.other_calendar_view(calendar, start, end)),
                )
                .await,
            );
        }
        results
    }

    async fn graph_pages(
        &self,
        mut url: String,
        scope: &'static str,
        mut page: impl FnMut(&Value),
    ) -> Result<()> {
        for _ in 0..MAX_PAGES {
            let mut request = Request::get(&url);
            request
                .headers
                .push(("Prefer".to_owned(), UTC_PREFERENCE.to_owned()));
            let answer = self.transport.send(request, Scope::graph(scope)).await?;
            if !answer.is_success() {
                return Err(Error::Session(session::Error::api(
                    answer.status,
                    &url,
                    answer.body,
                )));
            }
            page(&answer.body);
            match answer.body.get("@odata.nextLink").and_then(Value::as_str) {
                Some(next) => url = next.to_owned(),
                None => return Ok(()),
            }
        }
        log::warn!("Graph list cut after {MAX_PAGES} pages");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use chrono_tz::Tz;
    use serde_json::json;

    use super::*;

    #[test]
    fn the_default_calendar_stays_out_of_the_other_calendars() {
        let me = json!({"name": "Me", "address": "me@example.com"});
        let body = json!({"value": [
            {"id": "AAA", "name": "Calendar", "isDefaultCalendar": true, "owner": me},
            {"id": "BBB", "name": "Holidays in Italy", "isDefaultCalendar": false, "owner": me},
            {"id": "CCC", "name": "Birthdays"},
            {"id": "DDD", "name": "Megan Bowen", "owner": {"address": "megan@example.com"}},
        ]});
        let calendars = parse_mailbox_calendars(&body);
        let names: Vec<(&str, bool)> = calendars
            .iter()
            .map(|c| (c.name.as_str(), c.owned))
            .collect();
        assert_eq!(
            names,
            [
                ("Holidays in Italy", true),
                ("Birthdays", true),
                ("Megan Bowen", false)
            ]
        );
        assert!(calendars.iter().all(|calendar| !calendar.group));
    }

    #[test]
    fn only_microsoft_365_groups_have_a_calendar() {
        let body = json!({"value": [
            {"id": "g1", "displayName": "Team vacation", "groupTypes": ["Unified"]},
            {"id": "g2", "displayName": "Security group", "groupTypes": []},
            {"id": "g3", "displayName": "Dynamic", "groupTypes": ["DynamicMembership", "Unified"]},
        ]});
        let groups = parse_group_calendars(&body);
        let ids: Vec<&str> = groups.iter().map(|group| group.id.as_str()).collect();
        assert_eq!(ids, ["g1", "g3"]);
        assert!(groups.iter().all(|group| group.group));
    }

    fn offset(hours: i32) -> FixedOffset {
        FixedOffset::east_opt(hours * 3600).unwrap()
    }

    #[test]
    fn a_holiday_keeps_its_day_from_samoa_to_new_zealand_summer() {
        let christmas = Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap();
        for hours in [-11, -10, -5, 0, 1, 9, 13, 14] {
            let start = christmas - Duration::hours(hours.into());
            let body = json!({"value": [{
                "id": "h1",
                "isAllDay": true,
                "start": {"dateTime": start.format(GRAPH_READ_FORMAT).to_string()},
                "end": {"dateTime": (start + Duration::days(1)).format(GRAPH_READ_FORMAT).to_string()},
            }]});
            let events = parse_graph_events(&body, &offset(hours));
            assert_eq!(events[0].start, christmas, "UTC{hours:+}");
            assert_eq!(events[0].end, christmas + Duration::days(1), "UTC{hours:+}");
        }
    }

    #[test]
    fn a_holiday_moved_into_utc_keeps_its_own_day() {
        let body = json!({"value": [{
            "id": "h1",
            "subject": "Christmas Day",
            "isAllDay": true,
            "showAs": "free",
            "start": {"dateTime": "2026-12-24T23:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-25T23:00:00.0000000", "timeZone": "UTC"},
        }]});
        let events = parse_graph_events(&body, &offset(1));
        assert_eq!(events.len(), 1);
        let holiday = &events[0];
        assert!(holiday.all_day);
        assert_eq!(
            holiday.start,
            Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap()
        );
        assert_eq!(
            holiday.end,
            Utc.with_ymd_and_hms(2026, 12, 26, 0, 0, 0).unwrap()
        );
        assert_eq!(holiday.source, CalendarSource::OutlookOther);
        assert_eq!(holiday.show_as, super::super::ShowAs::Free);
    }

    #[test]
    fn an_all_day_event_written_far_away_keeps_the_day_of_its_own_zone() {
        let day = |date| Utc.with_ymd_and_hms(2026, 12, date, 0, 0, 0).unwrap();
        for (zone, start, end) in [
            (
                "Pacific Standard Time",
                "2026-12-16T08:00:00",
                "2026-12-17T08:00:00",
            ),
            (
                "New Zealand Standard Time",
                "2026-12-15T11:00:00",
                "2026-12-16T11:00:00",
            ),
            ("UTC", "2026-12-16T00:00:00", "2026-12-17T00:00:00"),
        ] {
            let body = json!({"value": [{
                "id": "h1",
                "isAllDay": true,
                "originalStartTimeZone": zone,
                "start": {"dateTime": start, "timeZone": "UTC"},
                "end": {"dateTime": end, "timeZone": "UTC"},
            }]});
            for computer in [
                Tz::Asia__Kolkata,
                Tz::Europe__Berlin,
                Tz::America__Los_Angeles,
                Tz::Pacific__Auckland,
            ] {
                let event = &parse_graph_events(&body, &computer)[0];
                let shown = (event.start, event.end);
                assert_eq!(shown, (day(16), day(17)), "{zone} seen in {computer}");
            }
        }
    }

    #[test]
    fn an_all_day_event_of_the_other_half_of_the_year_keeps_its_day() {
        // Midnight in Auckland is 11:00 UTC in January and 12:00 UTC in July.
        for (start, end, month) in [
            ("2026-01-14T11:00:00", "2026-01-15T11:00:00", 1),
            ("2026-07-14T12:00:00", "2026-07-15T12:00:00", 7),
        ] {
            let body = json!({"value": [{
                "id": "h1",
                "isAllDay": true,
                "start": {"dateTime": start, "timeZone": "UTC"},
                "end": {"dateTime": end, "timeZone": "UTC"},
            }]});
            let event = &parse_graph_events(&body, &Tz::Pacific__Auckland)[0];
            let day = Utc.with_ymd_and_hms(2026, month, 15, 0, 0, 0).unwrap();
            assert_eq!((event.start, event.end), (day, day + Duration::days(1)));
        }
    }

    #[test]
    fn a_timed_group_event_reads_its_organizer_and_join_link() {
        let body = json!({"value": [{
            "id": "e1",
            "subject": "Planning",
            "start": {"dateTime": "2026-12-14T09:30:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-14T10:00:00.0000000", "timeZone": "UTC"},
            "organizer": {"emailAddress": {"name": "Megan Bowen", "address": "megan@example.com"}},
            "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/x"},
            "responseStatus": {"response": "accepted"},
            "iCalUId": "uid-1",
        }]});
        let event = &parse_graph_events(&body, &offset(1))[0];
        assert!(!event.all_day);
        assert_eq!(
            event.start,
            Utc.with_ymd_and_hms(2026, 12, 14, 9, 30, 0).unwrap()
        );
        assert_eq!(event.organizer_name.as_deref(), Some("Megan Bowen"));
        assert!(event.online);
        assert_eq!(event.ical_uid.as_deref(), Some("uid-1"));
        assert_eq!(event.response, super::super::ResponseType::Accepted);
    }

    #[test]
    fn a_refused_scope_counts_as_missing_permission_and_a_timeout_does_not() {
        let api = |status| Error::Session(session::Error::api(status, "u", json!({})));
        assert!(missing_permission(&api(403)));
        assert!(missing_permission(&api(401)));
        assert!(!missing_permission(&api(429)));
        let token = |detail: &str| {
            Error::Session(session::Error::NoFreshToken {
                scope: "s".into(),
                detail: detail.into(),
            })
        };
        assert!(missing_permission(&token(
            " (AADSTS65001: The user or administrator has not consented)"
        )));
        assert!(!missing_permission(&token(" [teams: waiting for the tab]")));
        assert!(missing_permission(&token(
            " (token refresh failed in teams: the app is not granted https://graph.microsoft.com/Group.Read.All)"
        )));
        let login = |reason: &str| Error::Session(session::Error::LoginRequired(reason.into()));
        assert!(missing_permission(&login(
            "the Teams web app is not granted https://graph.microsoft.com/Group.Read.All"
        )));
        assert!(!missing_permission(&login("the session expired")));
    }

    #[test]
    fn a_group_calendar_reads_from_the_group() {
        let start = Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap();
        let end = start + Duration::days(7);
        let group = OtherCalendar {
            id: "g1".into(),
            name: "Team".into(),
            group: true,
            owned: false,
        };
        assert_eq!(
            calendar_view_url(&group, start, end),
            "https://graph.microsoft.com/v1.0/groups/g1/calendar/calendarView?startDateTime=2026-12-14T00:00:00Z&endDateTime=2026-12-21T00:00:00Z&$orderby=start/dateTime&$top=100"
        );
        let mailbox = OtherCalendar {
            group: false,
            ..group
        };
        assert!(
            calendar_view_url(&mailbox, start, end)
                .starts_with("https://graph.microsoft.com/v1.0/me/calendars/g1/calendarView?")
        );
    }
}
