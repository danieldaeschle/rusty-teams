use chrono::{DateTime, Datelike, NaiveDateTime, Utc, Weekday};
use serde_json::{Value, json};
use session::{GRAPH, Method, Request, Scope};

use super::{Calendar, EventReminder, ShowAs};
use crate::cards::CardTransport;
use crate::error::{Error, Result};
use crate::messages::encode;

pub(super) const CALENDARS_SCOPE: &str = "Calendars.ReadWrite";
pub(super) const GRAPH_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S";
const GRAPH_DATE_FORMAT: &str = "%Y-%m-%d";
pub(super) const TIME_ZONE: &str = "UTC";
/// What Exchange calls a mailbox zone it has no name for. Graph does not take it back.
const UNNAMED_TIME_ZONE: &str = "Customized Time Zone";
const ONLINE_PROVIDER: &str = "teamsForBusiness";
pub(super) const NOT_FOUND: u16 = 404;
const WORK_WEEK: [Weekday; 5] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Never,
    Daily,
    Weekdays,
    Weekly,
}

impl Repeat {
    pub const ALL: [Repeat; 4] = [
        Repeat::Never,
        Repeat::Daily,
        Repeat::Weekdays,
        Repeat::Weekly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Repeat::Never => "Does not repeat",
            Repeat::Daily => "Daily",
            Repeat::Weekdays => "Weekdays",
            Repeat::Weekly => "Weekly",
        }
    }
}

impl ShowAs {
    /// The choices of the Show as menu.
    pub const ALL: [ShowAs; 5] = [
        ShowAs::Free,
        ShowAs::WorkingElsewhere,
        ShowAs::Tentative,
        ShowAs::Busy,
        ShowAs::OutOfOffice,
    ];

    /// Graph `freeBusyStatus` value of the event's `showAs`.
    pub fn graph_value(self) -> &'static str {
        match self {
            ShowAs::Free => "free",
            ShowAs::WorkingElsewhere => "workingElsewhere",
            ShowAs::Tentative => "tentative",
            ShowAs::Busy => "busy",
            ShowAs::OutOfOffice => "oof",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attendee {
    pub name: String,
    pub address: String,
}

/// What the user can set on a new event besides its people, place and time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventOptions {
    /// The event covers whole days: its times are midnights, the end is the day after the last.
    pub all_day: bool,
    pub teams_meeting: bool,
    /// `None` leaves the reminder to the calendar's own default.
    pub reminder: Option<EventReminder>,
    /// Outlook category names.
    pub categories: Vec<String>,
    pub private: bool,
}

impl Default for EventOptions {
    fn default() -> Self {
        EventOptions {
            all_day: false,
            teams_meeting: true,
            reminder: None,
            categories: Vec::new(),
            private: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub local_start: NaiveDateTime,
    pub local_end: NaiveDateTime,
    pub time_zone_name: Option<String>,
    /// Days the mailbox-zone date is ahead of the date the user picked (-1, 0 or 1). A
    /// meeting on weekdays keeps the user's weekdays when the zones fall on other dates.
    pub day_shift: i64,
    pub attendees: Vec<Attendee>,
    pub optional_attendees: Vec<Attendee>,
    pub repeat: Repeat,
    pub details: String,
    pub show_as: ShowAs,
    /// Rooms to book: each gets the invitation as a resource.
    pub rooms: Vec<Attendee>,
    /// Typed place that is not a room of the organization.
    pub location: Option<String>,
    pub options: EventOptions,
}

impl NewEvent {
    /// The rooms and the typed place as one line, as Outlook shows them.
    pub fn location_line(&self) -> Option<String> {
        let names: Vec<&str> = self
            .rooms
            .iter()
            .map(|room| room.name.as_str())
            .chain(self.location.as_deref())
            .collect();
        (!names.is_empty()).then(|| names.join("; "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedEvent {
    pub id: String,
    pub ical_uid: Option<String>,
    pub join_url: Option<String>,
    pub ical_uid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Accept,
    Tentative,
    Decline,
}

impl Reply {
    fn action(self) -> &'static str {
        match self {
            Reply::Accept => "accept",
            Reply::Tentative => "tentativelyAccept",
            Reply::Decline => "decline",
        }
    }
}

fn shift_weekday(day: Weekday, days: i64) -> Weekday {
    let index = (i64::from(day.num_days_from_monday()) + days).rem_euclid(7);
    Weekday::try_from(index as u8).unwrap_or(day)
}

fn day_name(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "monday",
        Weekday::Tue => "tuesday",
        Weekday::Wed => "wednesday",
        Weekday::Thu => "thursday",
        Weekday::Fri => "friday",
        Weekday::Sat => "saturday",
        Weekday::Sun => "sunday",
    }
}

/// The mailbox zone an all-day event is written in. `None` when the mailbox has none that Graph
/// takes: the computer's zone is used then.
pub fn all_day_zone(mailbox_zone: Option<&str>) -> Option<&str> {
    mailbox_zone.filter(|name| *name != UNNAMED_TIME_ZONE)
}

fn graph_time(event: &NewEvent, local: NaiveDateTime, utc: DateTime<Utc>) -> Value {
    if event.options.all_day {
        // Graph wants midnights. In a zone other than the mailbox's the day would be moved.
        let time_zone = all_day_zone(event.time_zone_name.as_deref())
            .map(str::to_owned)
            .or_else(|| iana_time_zone::get_timezone().ok())
            .unwrap_or_else(|| TIME_ZONE.to_owned());
        return json!({
            "dateTime": local.format(GRAPH_TIME_FORMAT).to_string(),
            "timeZone": time_zone,
        });
    }
    match &event.time_zone_name {
        Some(time_zone_name)
            if event.repeat != Repeat::Never
                || crate::ical::resolve_tzid(time_zone_name)
                    .and_then(|zone| local.and_local_timezone(zone).single())
                    .is_some_and(|zoned| zoned.with_timezone(&Utc) == utc) =>
        {
            json!({
                "dateTime": local.format(GRAPH_TIME_FORMAT).to_string(),
                "timeZone": time_zone_name,
            })
        }
        _ => json!({
            "dateTime": utc.format(GRAPH_TIME_FORMAT).to_string(),
            "timeZone": TIME_ZONE,
        }),
    }
}

fn attendees(event: &NewEvent) -> Value {
    let entry = |attendee: &Attendee, kind: &str| {
        json!({
            "type": kind,
            "emailAddress": {"address": attendee.address, "name": attendee.name},
        })
    };
    event
        .attendees
        .iter()
        .map(|attendee| entry(attendee, "required"))
        .chain(
            event
                .optional_attendees
                .iter()
                .map(|attendee| entry(attendee, "optional")),
        )
        .chain(event.rooms.iter().map(|room| entry(room, "resource")))
        .collect()
}

/// Graph keeps `location` and `locations` in step, so only one of them is sent.
fn set_locations(body: &mut Value, event: &NewEvent) {
    let mut locations: Vec<Value> = event
        .rooms
        .iter()
        .map(|room| json!({"displayName": room.name, "locationEmailAddress": room.address}))
        .chain(
            event
                .location
                .iter()
                .map(|place| json!({"displayName": place})),
        )
        .collect();
    match locations.len() {
        0 => {}
        1 => body["location"] = locations.remove(0),
        _ => body["locations"] = Value::Array(locations),
    }
}

fn recurrence(repeat: Repeat, start: NaiveDateTime, day_shift: i64) -> Option<Value> {
    let (pattern_type, days): (&str, Vec<Weekday>) = match repeat {
        Repeat::Never => return None,
        Repeat::Daily => ("daily", Vec::new()),
        Repeat::Weekdays => (
            "weekly",
            WORK_WEEK
                .iter()
                .map(|day| shift_weekday(*day, day_shift))
                .collect(),
        ),
        Repeat::Weekly => ("weekly", vec![start.weekday()]),
    };
    let mut pattern = json!({"type": pattern_type, "interval": 1});
    if !days.is_empty() {
        pattern["daysOfWeek"] = days.into_iter().map(day_name).collect();
        pattern["firstDayOfWeek"] = json!("monday");
    }
    Some(json!({
        "pattern": pattern,
        "range": {
            "type": "noEnd",
            "startDate": start.format(GRAPH_DATE_FORMAT).to_string(),
        },
    }))
}

/// Everything but the details and the online meeting.
fn common_body(event: &NewEvent) -> Value {
    let options = &event.options;
    let mut body = json!({
        "subject": event.subject,
        "start": graph_time(event, event.local_start, event.start),
        "end": graph_time(event, event.local_end, event.end),
        "attendees": attendees(event),
        "showAs": event.show_as.graph_value(),
    });
    set_locations(&mut body, event);
    if options.all_day {
        body["isAllDay"] = json!(true);
    }
    match options.reminder {
        Some(EventReminder::Off) => body["isReminderOn"] = json!(false),
        Some(EventReminder::MinutesBefore(minutes)) => {
            body["isReminderOn"] = json!(true);
            body["reminderMinutesBeforeStart"] = json!(minutes);
        }
        None => {}
    }
    if !options.categories.is_empty() {
        body["categories"] = json!(options.categories);
    }
    if options.private {
        body["sensitivity"] = json!("private");
    }
    if let Some(recurrence) = recurrence(event.repeat, event.local_start, event.day_shift) {
        body["recurrence"] = recurrence;
    }
    body
}

pub fn new_event_body(event: &NewEvent) -> Value {
    let mut body = common_body(event);
    body["isOnlineMeeting"] = json!(event.options.teams_meeting);
    if event.options.teams_meeting {
        body["onlineMeetingProvider"] = json!(ONLINE_PROVIDER);
    }
    if !event.details.trim().is_empty() {
        body["body"] = json!({"contentType": "text", "content": event.details});
    }
    body
}

/// Outlook insert when the Teams join URL already exists (multi-target create).
pub fn new_event_body_with_join(event: &NewEvent, join_url: &str) -> Value {
    let mut details = event.details.clone();
    if !details.is_empty() {
        details.push_str("\n\n");
    }
    details.push_str(join_url);
    let mut body = common_body(event);
    body["body"] = json!({"contentType": "text", "content": details});
    body["isOnlineMeeting"] = json!(false);
    if event.location_line().is_none() {
        body["location"] = json!({"displayName": join_url});
    }
    body
}

pub fn parse_created_event(body: &Value) -> Option<CreatedEvent> {
    Some(CreatedEvent {
        id: body.get("id")?.as_str()?.to_owned(),
        ical_uid: body
            .get("iCalUId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        join_url: body
            .pointer("/onlineMeeting/joinUrl")
            .and_then(Value::as_str)
            .map(str::to_owned),
        ical_uid: body
            .get("iCalUId")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn events_url() -> String {
    format!("{GRAPH}/v1.0/me/events")
}

pub(super) fn event_item_url(event_id: &str) -> String {
    format!("{}/{}", events_url(), encode(event_id))
}

// Include `body` — series occurrences often have an empty bodyPreview while the
// full HTML agenda lives in body.content (body_preview_text already falls back).
const EVENT_DETAIL_SELECT: &str = "id,subject,body,bodyPreview,location,attendees,type,seriesMasterId,isOnlineMeeting,onlineMeeting,organizer,isAllDay,isCancelled,iCalUId,lastModifiedDateTime,originalStartTimeZone,sensitivity,showAs,isReminderOn,reminderMinutesBeforeStart,categories,allowNewTimeProposals";

fn event_details_url(event_id: &str) -> String {
    format!(
        "{}?$select={}",
        event_item_url(event_id),
        encode(EVENT_DETAIL_SELECT)
    )
}

pub(super) fn reply_url(event_id: &str, reply: Reply) -> String {
    format!("{}/{}", event_item_url(event_id), reply.action())
}

fn forward_url(event_id: &str) -> String {
    format!("{}/forward", event_item_url(event_id))
}

fn lookup_url(ical_uid: &str) -> String {
    format!(
        "{}?$filter={}&$select=id&$top=1",
        events_url(),
        encode(&format!("iCalUId eq '{}'", ical_uid.replace('\'', "''")))
    )
}

pub(super) fn api_error(answer: session::ApiResponse, url: &str) -> Error {
    Error::Session(session::Error::api(answer.status, url, answer.body))
}

fn details_have_agenda(entry: &Value) -> bool {
    entry
        .get("bodyPreview")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty())
        || entry
            .get("bodyContent")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
        || entry
            .pointer("/body/content")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
}

fn merge_detail_bodies(mut graph: Value, teams: Value) -> Value {
    if let Some(content) = teams.get("bodyContent").cloned() {
        match graph.as_object_mut() {
            Some(map) => {
                map.entry("bodyContent").or_insert(content);
            }
            None => return teams,
        }
    }
    if let Some(attendees) = teams.get("attendees").cloned() {
        if graph
            .get("attendees")
            .and_then(Value::as_array)
            .is_none_or(|a| a.is_empty())
        {
            if let Some(map) = graph.as_object_mut() {
                map.insert("attendees".into(), attendees);
            }
        }
    }
    graph
}

impl<T: CardTransport> Calendar<T> {
    pub async fn create_event(&self, event: &NewEvent) -> Result<CreatedEvent> {
        self.create_event_body(event, new_event_body(event)).await
    }

    pub async fn create_event_with_join(
        &self,
        event: &NewEvent,
        join_url: &str,
    ) -> Result<CreatedEvent> {
        let mut created = self
            .create_event_body(event, new_event_body_with_join(event, join_url))
            .await?;
        if created.join_url.is_none() {
            created.join_url = Some(join_url.to_owned());
        }
        Ok(created)
    }

    async fn create_event_body(&self, event: &NewEvent, body: Value) -> Result<CreatedEvent> {
        let _ = event;
        let url = events_url();
        let request = Request::with_body(Method::Post, &url, body);
        let answer = self
            .transport
            .send(request, Scope::graph(CALENDARS_SCOPE))
            .await?;
        if !answer.is_success() {
            return Err(api_error(answer, &url));
        }
        parse_created_event(&answer.body).ok_or_else(|| api_error(answer, &url))
    }

    pub async fn respond(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        reply: Reply,
        send_response: bool,
        comment: &str,
    ) -> Result<()> {
        let answer = self
            .send_reply(event_id, reply, send_response, comment)
            .await?;
        if answer.is_success() {
            return Ok(());
        }
        let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) else {
            return Err(api_error(answer, &reply_url(event_id, reply)));
        };
        let graph_id = self.graph_event_id(ical_uid).await?;
        let retried = self
            .send_reply(&graph_id, reply, send_response, comment)
            .await?;
        if retried.is_success() {
            return Ok(());
        }
        Err(api_error(retried, &reply_url(&graph_id, reply)))
    }

    pub async fn forward(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        recipients: &[Attendee],
        comment: &str,
    ) -> Result<()> {
        let answer = self.send_forward(event_id, recipients, comment).await?;
        if answer.is_success() {
            return Ok(());
        }
        let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) else {
            return Err(api_error(answer, &forward_url(event_id)));
        };
        let graph_id = self.graph_event_id(ical_uid).await?;
        let retried = self.send_forward(&graph_id, recipients, comment).await?;
        if retried.is_success() {
            return Ok(());
        }
        Err(api_error(retried, &forward_url(&graph_id)))
    }

    pub async fn event_details(&self, event_id: &str, ical_uid: Option<&str>) -> Result<Value> {
        let answer = self.fetch_event(event_id).await?;
        if answer.is_success() {
            if details_have_agenda(&answer.body) {
                return Ok(answer.body);
            }
            // Graph can return RSVP fields with an empty body on occurrences;
            // Teams MT beta carries bodyContent + attendees for the same objectId.
            if let Ok(teams) = self.fetch_teams_event(event_id).await {
                if teams.is_success() && details_have_agenda(&teams.body) {
                    return Ok(merge_detail_bodies(answer.body, teams.body));
                }
            }
            return Ok(answer.body);
        }
        if let Ok(teams) = self.fetch_teams_event(event_id).await {
            if teams.is_success() {
                return Ok(teams.body);
            }
        }
        let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) else {
            return Err(api_error(answer, &event_details_url(event_id)));
        };
        let graph_id = self.graph_event_id(ical_uid).await?;
        let retried = self.fetch_event(&graph_id).await?;
        if retried.is_success() {
            return Ok(retried.body);
        }
        Err(api_error(retried, &event_details_url(&graph_id)))
    }

    async fn fetch_teams_event(&self, event_id: &str) -> Result<session::ApiResponse> {
        let url = self.teams_event_url(event_id);
        self.transport
            .send(Request::get(&url), crate::cards::spaces_scope())
            .await
    }

    pub async fn delete_event(&self, event_id: &str, ical_uid: Option<&str>) -> Result<()> {
        let answer = self.send_delete(event_id).await?;
        if answer.is_success() {
            return Ok(());
        }
        let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) else {
            return Err(api_error(answer, &event_item_url(event_id)));
        };
        let graph_id = self.graph_event_id(ical_uid).await?;
        let retried = self.send_delete(&graph_id).await?;
        if retried.is_success() {
            return Ok(());
        }
        Err(api_error(retried, &event_item_url(&graph_id)))
    }

    async fn send_delete(&self, event_id: &str) -> Result<session::ApiResponse> {
        self.transport
            .send(
                Request::delete(event_item_url(event_id)),
                Scope::graph(CALENDARS_SCOPE),
            )
            .await
    }

    async fn send_reply(
        &self,
        event_id: &str,
        reply: Reply,
        send_response: bool,
        comment: &str,
    ) -> Result<session::ApiResponse> {
        let request = Request::with_body(
            Method::Post,
            reply_url(event_id, reply),
            json!({
                "comment": if send_response { comment } else { "" },
                "sendResponse": send_response,
            }),
        );
        self.transport
            .send(request, Scope::graph(CALENDARS_SCOPE))
            .await
    }

    async fn send_forward(
        &self,
        event_id: &str,
        recipients: &[Attendee],
        comment: &str,
    ) -> Result<session::ApiResponse> {
        let request = Request::with_body(
            Method::Post,
            forward_url(event_id),
            json!({
                "toRecipients": recipients.iter().map(|recipient| json!({
                    "emailAddress": {"address": recipient.address, "name": recipient.name},
                })).collect::<Vec<_>>(),
                "comment": comment,
            }),
        );
        self.transport
            .send(request, Scope::graph(CALENDARS_SCOPE))
            .await
    }

    async fn fetch_event(&self, event_id: &str) -> Result<session::ApiResponse> {
        self.transport
            .send(
                Request::get(event_details_url(event_id)),
                Scope::graph(CALENDARS_SCOPE),
            )
            .await
    }

    pub(super) async fn graph_event_id(&self, ical_uid: &str) -> Result<String> {
        let url = lookup_url(ical_uid);
        let answer = self
            .transport
            .send(Request::get(&url), Scope::graph(CALENDARS_SCOPE))
            .await?;
        if !answer.is_success() {
            return Err(api_error(answer, &url));
        }
        answer
            .body
            .pointer("/value/0/id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| api_error(answer, &url))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use chrono::TimeZone;

    use super::*;
    use crate::calendar::Calendar;

    struct Scripted {
        answers: Mutex<Vec<(u16, Value)>>,
        sent: Mutex<Vec<(Method, String, Option<Value>)>>,
    }

    impl Scripted {
        fn new(answers: Vec<(u16, Value)>) -> Self {
            Scripted {
                answers: Mutex::new(answers),
                sent: Mutex::new(Vec::new()),
            }
        }
    }

    impl CardTransport for Scripted {
        async fn send(&self, request: Request, scope: Scope) -> Result<session::ApiResponse> {
            let graph = Scope::graph(CALENDARS_SCOPE);
            let spaces = crate::cards::spaces_scope();
            assert!(
                scope == graph || scope == spaces,
                "unexpected scope {scope:?}"
            );
            self.sent
                .lock()
                .unwrap()
                .push((request.method, request.url, request.body));
            let (status, body) = self.answers.lock().unwrap().remove(0);
            Ok(session::ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
    }

    fn zoned(repeat: Repeat, local_start: NaiveDateTime, offset_hours: i64) -> NewEvent {
        let utc_start = local_start.and_utc() - chrono::Duration::hours(offset_hours);
        NewEvent {
            start: utc_start,
            end: utc_start + chrono::Duration::minutes(30),
            local_start,
            local_end: local_start + chrono::Duration::minutes(30),
            time_zone_name: Some("W. Europe Standard Time".into()),
            ..event(repeat)
        }
    }

    fn event(repeat: Repeat) -> NewEvent {
        NewEvent {
            subject: "Planning".into(),
            start: Utc.with_ymd_and_hms(2026, 10, 14, 9, 30, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, 14, 10, 0, 0).unwrap(),
            local_start: local(2026, 10, 14, 11, 30),
            local_end: local(2026, 10, 14, 12, 0),
            time_zone_name: None,
            day_shift: 0,
            attendees: vec![Attendee {
                name: "Mara Lindqvist".into(),
                address: "mara@example.invalid".into(),
            }],
            optional_attendees: Vec::new(),
            repeat,
            details: String::new(),
            show_as: ShowAs::Busy,
            rooms: Vec::new(),
            location: None,
            options: EventOptions::default(),
        }
    }

    fn with_options(options: EventOptions) -> NewEvent {
        NewEvent {
            options,
            ..event(Repeat::Never)
        }
    }

    #[test]
    fn untouched_options_send_nothing_but_the_teams_meeting() {
        let body = new_event_body(&event(Repeat::Never));
        assert_eq!(body["isOnlineMeeting"], true);
        for key in [
            "isAllDay",
            "isReminderOn",
            "reminderMinutesBeforeStart",
            "categories",
            "sensitivity",
        ] {
            assert!(body.get(key).is_none(), "{key}");
        }
    }

    #[test]
    fn options_go_out_in_both_bodies() {
        let event = with_options(EventOptions {
            reminder: Some(EventReminder::MinutesBefore(0)),
            categories: vec!["Blue category".into()],
            private: true,
            ..Default::default()
        });
        for body in [
            new_event_body(&event),
            new_event_body_with_join(&event, "https://teams.example.invalid/join"),
        ] {
            assert_eq!(body["isReminderOn"], true);
            assert_eq!(body["reminderMinutesBeforeStart"], 0);
            assert_eq!(body["categories"], json!(["Blue category"]));
            assert_eq!(body["sensitivity"], "private");
        }
        let silent = new_event_body(&with_options(EventOptions {
            reminder: Some(EventReminder::Off),
            ..Default::default()
        }));
        assert_eq!(silent["isReminderOn"], false);
        assert!(silent.get("reminderMinutesBeforeStart").is_none());
    }

    #[test]
    fn an_event_without_a_teams_meeting_names_no_provider() {
        let body = new_event_body(&with_options(EventOptions {
            teams_meeting: false,
            ..Default::default()
        }));
        assert_eq!(body["isOnlineMeeting"], false);
        assert!(body.get("onlineMeetingProvider").is_none());
    }

    #[test]
    fn an_all_day_event_runs_from_midnight_to_midnight_in_the_mailbox_zone() {
        let midnight = local(2026, 10, 14, 0, 0);
        let next = local(2026, 10, 15, 0, 0);
        let body = new_event_body(&NewEvent {
            start: midnight.and_utc(),
            end: next.and_utc(),
            local_start: midnight,
            local_end: next,
            time_zone_name: Some("Pacific Standard Time".into()),
            ..with_options(EventOptions {
                all_day: true,
                ..Default::default()
            })
        });
        assert_eq!(body["isAllDay"], true);
        assert_eq!(
            body["start"],
            json!({"dateTime": "2026-10-14T00:00:00", "timeZone": "Pacific Standard Time"})
        );
        assert_eq!(
            body["end"],
            json!({"dateTime": "2026-10-15T00:00:00", "timeZone": "Pacific Standard Time"})
        );
        let unnamed = new_event_body(&NewEvent {
            time_zone_name: Some(UNNAMED_TIME_ZONE.into()),
            ..with_options(EventOptions {
                all_day: true,
                ..Default::default()
            })
        });
        assert_ne!(unnamed["start"]["timeZone"], UNNAMED_TIME_ZONE);
    }

    #[test]
    fn optional_attendees_are_marked_optional() {
        let body = new_event_body(&NewEvent {
            optional_attendees: vec![Attendee {
                name: "Jonas".into(),
                address: "jonas@example.invalid".into(),
            }],
            ..event(Repeat::Never)
        });
        assert_eq!(body["attendees"][0]["type"], "required");
        assert_eq!(body["attendees"][1]["type"], "optional");
        assert_eq!(
            body["attendees"][1]["emailAddress"]["address"],
            "jonas@example.invalid"
        );
    }

    fn room(number: u32) -> Attendee {
        Attendee {
            name: format!("Room {number}"),
            address: format!("room{number}@example.invalid"),
        }
    }

    #[test]
    fn a_room_is_invited_as_a_resource_and_is_the_location() {
        let event = NewEvent {
            rooms: vec![room(1)],
            ..event(Repeat::Never)
        };
        for body in [
            new_event_body(&event),
            new_event_body_with_join(&event, "https://teams.example.invalid/join"),
        ] {
            assert_eq!(body["attendees"][0]["type"], "required");
            assert_eq!(
                body["attendees"][1],
                json!({"type": "resource", "emailAddress": {"address": "room1@example.invalid", "name": "Room 1"}})
            );
            assert_eq!(
                body["location"],
                json!({"displayName": "Room 1", "locationEmailAddress": "room1@example.invalid"})
            );
            assert!(body.get("locations").is_none());
        }
    }

    #[test]
    fn several_places_go_out_as_locations_and_a_typed_one_invites_nobody() {
        let event = NewEvent {
            rooms: vec![room(1), room(2)],
            location: Some("Lobby".into()),
            ..event(Repeat::Never)
        };
        let body = new_event_body(&event);
        assert_eq!(body["attendees"].as_array().unwrap().len(), 3);
        assert_eq!(body["locations"].as_array().unwrap().len(), 3);
        assert_eq!(body["locations"][2], json!({"displayName": "Lobby"}));
        assert!(body.get("location").is_none());
        assert_eq!(
            event.location_line().as_deref(),
            Some("Room 1; Room 2; Lobby")
        );
    }

    #[test]
    fn a_one_time_meeting_keeps_its_instant_when_the_mailbox_zone_differs() {
        let event = zoned(Repeat::Never, local(2026, 10, 14, 11, 30), -7);
        for body in [
            new_event_body(&event),
            new_event_body_with_join(&event, "https://teams.example.invalid/join"),
        ] {
            assert_eq!(
                body["start"],
                json!({"dateTime": "2026-10-14T18:30:00", "timeZone": "UTC"})
            );
            assert_eq!(
                body["end"],
                json!({"dateTime": "2026-10-14T19:00:00", "timeZone": "UTC"})
            );
        }
        let matching = zoned(Repeat::Never, local(2026, 10, 14, 11, 30), 2);
        assert_eq!(
            new_event_body(&matching)["start"]["timeZone"],
            "W. Europe Standard Time"
        );
    }

    #[test]
    fn a_one_time_meeting_keeps_either_instant_of_a_repeated_hour() {
        for (offset, start_utc) in [(-4, "05:15:00"), (-5, "06:15:00")] {
            let mut event = zoned(Repeat::Never, local(2026, 11, 1, 1, 15), offset);
            event.time_zone_name = Some("Eastern Standard Time".into());
            let body = new_event_body(&event);
            assert_eq!(
                body["start"],
                json!({"dateTime": format!("2026-11-01T{start_utc}"), "timeZone": "UTC"})
            );
        }
    }

    #[test]
    fn join_first_body_puts_link_in_location_without_online_meeting() {
        let body = new_event_body_with_join(
            &event(Repeat::Never),
            "https://teams.microsoft.com/l/meetup-join/x",
        );
        assert_eq!(body["isOnlineMeeting"], false);
        assert_eq!(
            body["location"]["displayName"],
            "https://teams.microsoft.com/l/meetup-join/x"
        );
        assert!(
            body["body"]["content"]
                .as_str()
                .unwrap()
                .contains("teams.microsoft.com")
        );
    }

    #[test]
    fn the_body_asks_for_a_teams_meeting_with_utc_times() {
        let body = new_event_body(&event(Repeat::Never));
        assert_eq!(body["subject"], "Planning");
        assert_eq!(body["isOnlineMeeting"], true);
        assert_eq!(body["onlineMeetingProvider"], "teamsForBusiness");
        assert_eq!(body["start"]["dateTime"], "2026-10-14T09:30:00");
        assert_eq!(body["start"]["timeZone"], "UTC");
        assert_eq!(body["end"]["dateTime"], "2026-10-14T10:00:00");
        assert_eq!(body["attendees"][0]["type"], "required");
        assert_eq!(
            body["attendees"][0]["emailAddress"]["address"],
            "mara@example.invalid"
        );
        assert!(body.get("recurrence").is_none());
        assert!(body.get("body").is_none());
        assert!(body.get("location").is_none());
    }

    #[test]
    fn summer_and_winter_series_keep_the_same_local_time() {
        let summer = new_event_body(&zoned(Repeat::Weekly, local(2026, 7, 15, 9, 0), 2));
        let winter = new_event_body(&zoned(Repeat::Weekly, local(2026, 12, 16, 9, 0), 1));
        assert_eq!(summer["start"]["dateTime"], "2026-07-15T09:00:00");
        assert_eq!(winter["start"]["dateTime"], "2026-12-16T09:00:00");
        for body in [&summer, &winter] {
            assert_eq!(body["start"]["timeZone"], "W. Europe Standard Time");
            assert_eq!(body["end"]["dateTime"].as_str().unwrap()[11..], *"09:30:00");
            assert_eq!(body["end"]["timeZone"], "W. Europe Standard Time");
        }
    }

    #[test]
    fn a_local_half_past_midnight_keeps_its_local_weekday_and_start_date() {
        let body = new_event_body(&zoned(Repeat::Weekly, local(2026, 10, 14, 0, 30), 2));
        assert_eq!(body["start"]["dateTime"], "2026-10-14T00:30:00");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-14");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            json!(["wednesday"])
        );
    }

    #[test]
    fn without_a_zone_name_times_stay_utc_but_the_date_is_local() {
        let event = NewEvent {
            start: Utc.with_ymd_and_hms(2026, 10, 13, 22, 30, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, 13, 23, 0, 0).unwrap(),
            local_start: local(2026, 10, 14, 0, 30),
            local_end: local(2026, 10, 14, 1, 0),
            ..event(Repeat::Weekly)
        };
        let body = new_event_body(&event);
        assert_eq!(body["start"]["dateTime"], "2026-10-13T22:30:00");
        assert_eq!(body["start"]["timeZone"], "UTC");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-14");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            json!(["wednesday"])
        );
    }

    #[test]
    fn details_become_a_plain_text_body() {
        let body = new_event_body(&NewEvent {
            details: "Agenda: roadmap".into(),
            ..event(Repeat::Never)
        });
        assert_eq!(body["body"]["contentType"], "text");
        assert_eq!(body["body"]["content"], "Agenda: roadmap");
    }

    #[test]
    fn show_as_is_written_with_its_graph_value() {
        assert_eq!(new_event_body(&event(Repeat::Never))["showAs"], "busy");
        let away = NewEvent {
            show_as: ShowAs::OutOfOffice,
            ..event(Repeat::Never)
        };
        assert_eq!(new_event_body(&away)["showAs"], "oof");
        let elsewhere = NewEvent {
            show_as: ShowAs::WorkingElsewhere,
            ..event(Repeat::Never)
        };
        assert_eq!(
            new_event_body_with_join(&elsewhere, "https://example.invalid/join")["showAs"],
            "workingElsewhere"
        );
        let free = NewEvent {
            show_as: ShowAs::Free,
            ..event(Repeat::Never)
        };
        assert_eq!(new_event_body(&free)["showAs"], "free");
        let tentative = NewEvent {
            show_as: ShowAs::Tentative,
            ..event(Repeat::Never)
        };
        assert_eq!(new_event_body(&tentative)["showAs"], "tentative");
        assert!(crate::GoogleEventDraft::from(&free).transparent);
        assert!(!crate::GoogleEventDraft::from(&away).transparent);
    }

    #[test]
    fn recurrence_maps_to_graph_patterns() {
        let daily = new_event_body(&event(Repeat::Daily));
        assert_eq!(daily["recurrence"]["pattern"]["type"], "daily");
        assert_eq!(daily["recurrence"]["pattern"]["interval"], 1);
        assert_eq!(daily["recurrence"]["range"]["type"], "noEnd");
        assert_eq!(daily["recurrence"]["range"]["startDate"], "2026-10-14");
        let weekdays = new_event_body(&event(Repeat::Weekdays));
        assert_eq!(weekdays["recurrence"]["pattern"]["type"], "weekly");
        assert_eq!(
            weekdays["recurrence"]["pattern"]["daysOfWeek"],
            json!(["monday", "tuesday", "wednesday", "thursday", "friday"])
        );
        let weekly = new_event_body(&event(Repeat::Weekly));
        assert_eq!(
            weekly["recurrence"]["pattern"]["daysOfWeek"],
            json!(["wednesday"])
        );
    }

    #[test]
    fn the_created_event_carries_its_id_and_join_link() {
        let body = json!({"id": "AAMk", "iCalUId": "uid-1", "onlineMeeting": {"joinUrl": "https://example.invalid/join"}});
        assert_eq!(
            parse_created_event(&body),
            Some(CreatedEvent {
                id: "AAMk".into(),
                ical_uid: Some("uid-1".into()),
                join_url: Some("https://example.invalid/join".into()),
            })
        );
        assert_eq!(parse_created_event(&json!({})), None);
    }

    #[tokio::test]
    async fn create_event_posts_to_graph_events() {
        let calendar =
            Calendar::with_transport(Scripted::new(vec![(201, json!({"id": "AAMk"}))]), "emea");
        let created = calendar.create_event(&event(Repeat::Never)).await.unwrap();
        assert_eq!(created.id, "AAMk");
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0, Method::Post);
        assert_eq!(sent[0].1, "https://graph.microsoft.com/v1.0/me/events");
    }

    #[tokio::test]
    async fn create_event_failure_carries_the_service_message() {
        let calendar = Calendar::with_transport(
            Scripted::new(vec![(403, json!({"error": {"message": "Access denied"}}))]),
            "emea",
        );
        let error = calendar
            .create_event(&event(Repeat::Never))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("Access denied"));
    }

    #[tokio::test]
    async fn respond_posts_the_reply_with_the_send_flag() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(202, Value::Null)]), "emea");
        calendar
            .respond("AAMk=", None, Reply::Tentative, false, "ignored")
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].1,
            "https://graph.microsoft.com/v1.0/me/events/AAMk%3D/tentativelyAccept"
        );
        assert_eq!(
            sent[0].2,
            Some(json!({"comment": "", "sendResponse": false}))
        );
    }

    #[tokio::test]
    async fn respond_includes_comment_when_sending() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(202, Value::Null)]), "emea");
        calendar
            .respond("AAMk=", None, Reply::Accept, true, "See you there")
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].2,
            Some(json!({"comment": "See you there", "sendResponse": true}))
        );
    }

    #[tokio::test]
    async fn forward_posts_the_recipients_and_note() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(202, Value::Null)]), "emea");
        let ada = Attendee {
            name: "Ada Example".into(),
            address: "ada@example.com".into(),
        };
        calendar
            .forward("AAMk=", None, &[ada], "Join us")
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].1,
            "https://graph.microsoft.com/v1.0/me/events/AAMk%3D/forward"
        );
        assert_eq!(
            sent[0].2,
            Some(json!({
                "toRecipients": [{"emailAddress": {"address": "ada@example.com", "name": "Ada Example"}}],
                "comment": "Join us",
            }))
        );
    }

    #[tokio::test]
    async fn forward_retries_by_ical_uid_when_the_id_is_gone() {
        let calendar = Calendar::with_transport(
            Scripted::new(vec![
                (404, Value::Null),
                (200, json!({"value": [{"id": "fresh"}]})),
                (202, Value::Null),
            ]),
            "emea",
        );
        calendar
            .forward("stale", Some("uid-1"), &[], "")
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(
            sent[2].1,
            "https://graph.microsoft.com/v1.0/me/events/fresh/forward"
        );
    }

    #[tokio::test]
    async fn event_details_gets_selected_fields() {
        let calendar = Calendar::with_transport(
            Scripted::new(vec![(
                200,
                json!({
                    "id": "AAMk=",
                    "bodyPreview": "Agenda",
                    "location": {"displayName": "Microsoft Teams Meeting"},
                    "type": "occurrence",
                    "seriesMasterId": "master",
                    "attendees": [
                        {"status": {"response": "accepted"}},
                        {"status": {"response": "declined"}},
                        {"status": {"response": "none"}},
                    ]
                }),
            )]),
            "emea",
        );
        let body = calendar.event_details("AAMk=", None).await.unwrap();
        assert_eq!(body["bodyPreview"], "Agenda");
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0, Method::Get);
        assert!(sent[0].1.contains("/me/events/AAMk%3D?"));
        assert!(sent[0].1.contains("bodyPreview"));
        assert!(sent[0].1.contains("body"));
    }

    #[tokio::test]
    async fn event_details_merges_teams_body_when_graph_agenda_empty() {
        let calendar = Calendar::with_transport(
            Scripted::new(vec![
                (
                    200,
                    json!({
                        "id": "AAMk=",
                        "bodyPreview": "",
                        "attendees": [{"status": {"response": "accepted"}}]
                    }),
                ),
                (
                    200,
                    json!({
                        "bodyContent": "<p>Daily agenda</p>",
                        "attendees": [
                            {"status": {"response": "Accepted"}},
                            {"status": {"response": "NotResponded"}},
                        ]
                    }),
                ),
            ]),
            "emea",
        );
        let body = calendar.event_details("AAMk=", None).await.unwrap();
        assert_eq!(body["bodyContent"], "<p>Daily agenda</p>");
        let sent = calendar.transport.sent.lock().unwrap();
        assert!(sent[0].1.contains("graph.microsoft.com"));
        assert!(sent[1].1.contains("/beta/me/calendarEvents/"));
    }

    #[tokio::test]
    async fn delete_event_sends_graph_delete() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(204, Value::Null)]), "emea");
        calendar.delete_event("AAMk=", None).await.unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0, Method::Delete);
        assert_eq!(
            sent[0].1,
            "https://graph.microsoft.com/v1.0/me/events/AAMk%3D"
        );
    }

    #[tokio::test]
    async fn an_unknown_id_is_looked_up_by_its_ical_uid_once() {
        let calendar = Calendar::with_transport(
            Scripted::new(vec![
                (404, json!({"error": {"message": "not found"}})),
                (200, json!({"value": [{"id": "graph-id"}]})),
                (202, Value::Null),
            ]),
            "emea",
        );
        calendar
            .respond("mt-id", Some("uid-1"), Reply::Decline, true, "")
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert!(sent[1].1.contains("iCalUId%20eq%20'uid-1'"));
        assert!(sent[2].1.ends_with("/graph-id/decline"));
    }

    #[tokio::test]
    async fn a_missing_event_without_an_ical_uid_fails() {
        let calendar = Calendar::with_transport(
            Scripted::new(vec![(404, json!({"error": {"message": "not found"}}))]),
            "emea",
        );
        assert!(
            calendar
                .respond("mt-id", None, Reply::Accept, true, "")
                .await
                .is_err()
        );
    }
}
