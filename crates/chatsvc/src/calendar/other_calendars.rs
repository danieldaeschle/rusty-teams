//! The mailbox's other calendars (holidays, shared, secondary) and the Microsoft 365 group
//! calendars, read through Graph. The Teams middle tier only serves the default calendar.

use chrono::{DateTime, Duration, NaiveDateTime, NaiveTime, Utc};
use serde_json::Value;
use session::{GRAPH, Request, Scope};

use super::schedule::CALENDARS_SCOPE;
use super::{
    Calendar, CalendarEvent, CalendarSource, attendees_from_entry, body_html_text,
    body_preview_text, location_text, response_counts_from_attendees, series_flag,
    series_master_id, text,
};
use crate::cards::CardTransport;
use crate::error::{Error, Result};
use crate::messages::encode;

const QUERY_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";
const GRAPH_READ_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.f";
const UTC_PREFERENCE: &str = "outlook.timezone=\"UTC\"";
const GROUPS_SCOPE: &str = "Group.Read.All";
const MAX_PAGES: usize = 5;

/// A calendar other than the default one, as Graph lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherCalendar {
    /// Graph calendar id, or the group id for a group calendar.
    pub id: String,
    pub name: String,
    /// A Microsoft 365 group calendar (Outlook lists it under "Groups").
    pub group: bool,
}

/// The mailbox calendars without the default one, which the Teams view already shows.
pub fn parse_mailbox_calendars(body: &Value) -> Vec<OtherCalendar> {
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
            })
        })
        .collect()
}

/// Events of a Graph `calendarView` page, asked for in UTC.
pub fn parse_graph_events(body: &Value) -> Vec<CalendarEvent> {
    entries(body).filter_map(parse_graph_event).collect()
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
/// UTC the day before. The nearest midnight is the day it belongs to, as Google all-day events.
fn day_start(time: DateTime<Utc>) -> DateTime<Utc> {
    (time + Duration::hours(12))
        .date_naive()
        .and_time(NaiveTime::MIN)
        .and_utc()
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

fn parse_graph_event(entry: &Value) -> Option<CalendarEvent> {
    let all_day = entry
        .get("isAllDay")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut start = graph_time(entry.get("start")?)?;
    let mut end = graph_time(entry.get("end")?)?;
    if all_day {
        start = day_start(start);
        end = day_start(end).max(start + Duration::days(1));
    }
    let join_url = entry
        .pointer("/onlineMeeting/joinUrl")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    Some(CalendarEvent {
        object_id: text(entry, "id")?,
        subject: text(entry, "subject").unwrap_or_default(),
        start,
        end,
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
        "{base}?startDateTime={}&endDateTime={}&$top=100",
        start.format(QUERY_TIME_FORMAT),
        end.format(QUERY_TIME_FORMAT)
    )
}

impl<T: CardTransport> Calendar<T> {
    /// The mailbox calendars other than the default one.
    pub async fn mailbox_calendars(&self) -> Result<Vec<OtherCalendar>> {
        let url = format!("{GRAPH}/v1.0/me/calendars?$select=id,name,isDefaultCalendar&$top=100");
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
        } else {
            CALENDARS_SCOPE
        };
        let mut events = Vec::new();
        self.graph_pages(calendar_view_url(calendar, start, end), scope, |body| {
            events.extend(parse_graph_events(body))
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
                None => break,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::json;

    use super::*;

    #[test]
    fn the_default_calendar_stays_out_of_the_other_calendars() {
        let body = json!({"value": [
            {"id": "AAA", "name": "Calendar", "isDefaultCalendar": true},
            {"id": "BBB", "name": "Holidays in Italy", "isDefaultCalendar": false},
            {"id": "CCC", "name": "Birthdays"},
        ]});
        let calendars = parse_mailbox_calendars(&body);
        let names: Vec<&str> = calendars.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Holidays in Italy", "Birthdays"]);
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
        let events = parse_graph_events(&body);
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
        let event = &parse_graph_events(&body)[0];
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
    fn a_group_calendar_reads_from_the_group() {
        let start = Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap();
        let end = start + Duration::days(7);
        let group = OtherCalendar {
            id: "g1".into(),
            name: "Team".into(),
            group: true,
        };
        assert_eq!(
            calendar_view_url(&group, start, end),
            "https://graph.microsoft.com/v1.0/groups/g1/calendar/calendarView?startDateTime=2026-12-14T00:00:00Z&endDateTime=2026-12-21T00:00:00Z&$top=100"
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
