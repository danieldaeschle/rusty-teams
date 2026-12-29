use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use session::{ApiResponse, Method, Request, Session};
use tokio::sync::OnceCell;

use crate::cards::{CardTransport, DEFAULT_MT_REGION, SessionCardTransport, spaces_scope};
use crate::error::{Error, Result};
use crate::language_settings::with_headers;
use crate::messages::ensure_success;

mod all_day;
mod availability;
mod event_change;
mod merge;
mod other_calendars;
mod reminders;
mod repeat;
mod schedule;

pub use all_day::all_day_date;
pub use availability::{BusyTime, PersonSchedule, ScheduleItem, parse_schedules};
pub use event_change::{EventChange, EventReminder, ProposedTime};
pub use merge::{HomeCalendar, merge_calendar_events, normalize_join_url, same_meeting};
pub use other_calendars::{
    OtherCalendar, missing_permission, parse_graph_events, parse_group_calendars,
    parse_mailbox_calendars,
};
pub use reminders::{Reminder, parse_reminders};
pub use repeat::{MonthDay, Repeat, week_of_month};
pub use schedule::{
    Attendee, CreatedEvent, EventOptions, NewEvent, Reply, event_update_body, graph_zone,
    new_event_body, new_event_body_with_join, parse_created_event, reusable_event_text,
    series_move_body, split_event_body,
};

const QUERY_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";
const NAIVE_TIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.f";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ResponseType {
    Organizer,
    Accepted,
    Tentative,
    Declined,
    #[default]
    NotResponded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShowAs {
    Free,
    Tentative,
    #[default]
    Busy,
    OutOfOffice,
    WorkingElsewhere,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CalendarSource {
    #[default]
    Outlook,
    Google,
    CalDav,
    /// Read-only ICS subscription (holidays, shared links).
    Ics,
    /// Read-only: another calendar of the mailbox (holidays, shared) or a Microsoft 365 group
    /// calendar, read through Graph.
    OutlookOther,
}

impl CalendarSource {
    pub fn label(self) -> &'static str {
        match self {
            CalendarSource::Outlook => "Outlook",
            CalendarSource::Google => "Google",
            CalendarSource::CalDav => "CalDAV",
            CalendarSource::Ics => "ICS",
            CalendarSource::OutlookOther => "Outlook calendars",
        }
    }

    /// Events the app can show but not answer, change or delete.
    pub fn is_read_only(self) -> bool {
        matches!(self, CalendarSource::Ics | CalendarSource::OutlookOther)
    }

    pub fn is_outlook(self) -> bool {
        matches!(self, CalendarSource::Outlook)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AttendeeResponseCounts {
    pub accepted: u32,
    pub declined: u32,
    pub tentative: u32,
    pub not_responded: u32,
}

impl AttendeeResponseCounts {
    pub fn is_empty(self) -> bool {
        self.accepted == 0 && self.declined == 0 && self.tentative == 0 && self.not_responded == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventAttendee {
    pub name: String,
    pub address: Option<String>,
    pub response: ResponseType,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarEvent {
    pub object_id: String,
    pub subject: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
    pub cancelled: bool,
    pub online: bool,
    pub join_url: Option<String>,
    pub thread_id: Option<String>,
    pub organizer_name: Option<String>,
    pub organizer_address: Option<String>,
    pub ical_uid: Option<String>,
    /// Graph/Teams event `type`: singleInstance, occurrence, exception or seriesMaster.
    pub event_type: Option<String>,
    /// The event is the master of a recurring series, from `type` or `isSeriesMaster`.
    pub is_series_master: bool,
    pub last_modified: Option<DateTime<Utc>>,
    pub time_zone: Option<String>,
    /// Graph `sensitivity`: normal, personal, private or confidential.
    pub sensitivity: Option<String>,
    pub response: ResponseType,
    pub show_as: ShowAs,
    pub dial_in: Option<DialIn>,
    pub source: CalendarSource,
    pub account_id: Option<String>,
    pub calendar_id: Option<String>,
    /// When a merge collapsed duplicates, every contributing source.
    pub sources: Vec<CalendarSource>,
    pub location: Option<String>,
    pub body_preview: Option<String>,
    /// Full event body (HTML). `body_preview` from list payloads is server-truncated.
    pub body_html: Option<String>,
    pub series: bool,
    pub series_master_id: Option<String>,
    pub response_counts: Option<AttendeeResponseCounts>,
    pub attendees: Vec<EventAttendee>,
    /// Minutes before start (Google reminders). Empty when unknown.
    pub reminders: Vec<u32>,
    /// Google `source` title + URL (View source).
    pub source_link: Option<(String, String)>,
    /// Google `htmlLink` — open in Google Calendar.
    pub web_link: Option<String>,
    /// Display name of the calendar that owns the event (Google).
    pub calendar_name: Option<String>,
    /// Outlook category names, first one colors the event.
    pub categories: Vec<String>,
    /// The user's own Outlook reminder. `None` until the event's details are read.
    pub reminder: Option<EventReminder>,
    /// Whether the organizer lets invited people propose another time. `None` until the details
    /// are read.
    pub allow_time_proposals: Option<bool>,
    /// Nobody is invited (Teams `isAppointment`). `None` when the calendar does not say.
    pub appointment: Option<bool>,
}

impl CalendarEvent {
    /// Outlook lists the organizer among the attendees, often without the organizer response, so
    /// they are also known by address or, without one, by name.
    pub fn is_organizer(&self, attendee: &EventAttendee) -> bool {
        if attendee.response == ResponseType::Organizer {
            return true;
        }
        match (&attendee.address, &self.organizer_address) {
            (Some(address), Some(organizer)) => address.eq_ignore_ascii_case(organizer),
            _ => self.organizer_name.as_deref() == Some(attendee.name.as_str()),
        }
    }

    /// Whether there are others in it. A list without the guests says it with `appointment`;
    /// without that an online event counts as a meeting.
    pub fn is_meeting(&self) -> bool {
        let mut attendees = self.attendees.iter();
        attendees.any(|attendee| !self.is_organizer(attendee))
            || !self.appointment.unwrap_or(!self.online)
    }

    pub fn outlook_defaults() -> (
        CalendarSource,
        Option<String>,
        Option<String>,
        Vec<CalendarSource>,
    ) {
        (
            CalendarSource::Outlook,
            None,
            None,
            vec![CalendarSource::Outlook],
        )
    }
}

impl Default for CalendarEvent {
    fn default() -> Self {
        let (source, account_id, calendar_id, sources) = Self::outlook_defaults();
        CalendarEvent {
            object_id: String::new(),
            subject: String::new(),
            start: DateTime::<Utc>::UNIX_EPOCH,
            end: DateTime::<Utc>::UNIX_EPOCH,
            all_day: false,
            cancelled: false,
            online: false,
            join_url: None,
            thread_id: None,
            organizer_name: None,
            organizer_address: None,
            ical_uid: None,
            event_type: None,
            is_series_master: false,
            last_modified: None,
            time_zone: None,
            sensitivity: None,
            response: ResponseType::default(),
            show_as: ShowAs::default(),
            dial_in: None,
            source,
            account_id,
            calendar_id,
            sources,
            location: None,
            body_preview: None,
            body_html: None,
            series: false,
            series_master_id: None,
            response_counts: None,
            attendees: Vec::new(),
            reminders: Vec::new(),
            source_link: None,
            web_link: None,
            calendar_name: None,
            categories: Vec::new(),
            reminder: None,
            allow_time_proposals: None,
            appointment: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialIn {
    pub toll_number: String,
    pub conference_id: String,
    #[serde(default)]
    pub toll_free_number: Option<String>,
    #[serde(default)]
    pub dialin_url: Option<String>,
}

const JOIN_INFO_TITLE: &str = "Microsoft Teams meeting";

/// Formats a numeric Teams meeting ID into space-separated groups of three digits as in Teams
/// (`234567890123` -> `234 567 890 123`), leaving already-formatted or non-digit IDs intact.
pub fn format_meeting_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let digits: String = trimmed
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .collect();
    if digits.len() >= 9 && digits.chars().all(|character| character.is_ascii_digit()) {
        digits
            .as_bytes()
            .chunks(3)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        trimmed.to_owned()
    }
}

fn valid_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" || parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// The plain text Teams puts on the clipboard for "Copy join info".
pub fn join_info_text(join_url: &str, dial_in: Option<&DialIn>) -> String {
    join_info_text_with_details(Some(join_url), None, None, dial_in)
        .unwrap_or_else(|| format!("{JOIN_INFO_TITLE}\nJoin: {join_url}"))
}

/// Formats "Copy join info" clipboard text from whichever join link, meeting ID/passcode, and
/// phone dial-in details are available. Returns `None` when none of those fields are present.
pub fn join_info_text_with_details(
    join_url: Option<&str>,
    meeting_code: Option<&str>,
    passcode: Option<&str>,
    dial_in: Option<&DialIn>,
) -> Option<String> {
    let join_url = join_url.map(str::trim).filter(|value| !value.is_empty());
    let meeting_code = meeting_code
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let passcode = passcode.map(str::trim).filter(|value| !value.is_empty());
    let dial_in = dial_in.and_then(|dial_in| {
        let toll_number = dial_in.toll_number.trim();
        let conference_id = dial_in.conference_id.trim();
        if toll_number.is_empty() || conference_id.is_empty() {
            return None;
        }
        let toll_free_number = dial_in
            .toll_free_number
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let dialin_url = dial_in.dialin_url.as_deref().and_then(valid_https_url);
        Some((toll_number, conference_id, toll_free_number, dialin_url))
    });
    if join_url.is_none() && meeting_code.is_none() && dial_in.is_none() {
        return None;
    }
    let mut lines = vec![JOIN_INFO_TITLE.to_owned()];
    if let Some(join_url) = join_url {
        lines.push(format!("Join: {join_url}"));
    }
    if let Some(meeting_code) = meeting_code {
        lines.push(format!("Meeting ID: {}", format_meeting_id(meeting_code)));
        if let Some(passcode) = passcode {
            lines.push(format!("Passcode: {passcode}"));
        }
    }
    if let Some((toll_number, conference_id, toll_free_number, dialin_url)) = dial_in {
        lines.push(String::new());
        lines.push("Dial in by phone".to_owned());
        lines.push(format!("{toll_number},,{conference_id}#"));
        if let Some(toll_free) = toll_free_number {
            lines.push(format!("{toll_free},,{conference_id}#"));
        }
        lines.push(format!("Phone conference ID: {conference_id}#"));
        if let Some(dialin_url) = dialin_url {
            lines.push(format!("Find a local number: {dialin_url}"));
        }
    }
    Some(lines.join("\n"))
}

fn trimmed_field(entry: &Value, key: &str) -> Option<String> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn trimmed_pointer(entry: &Value, pointer: &str) -> Option<String> {
    entry
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn dial_in(entry: &Value) -> Option<DialIn> {
    let toll_number = trimmed_field(entry, "onlineMeetingTollNumber")
        .or_else(|| trimmed_pointer(entry, "/onlineMeeting/tollNumber"))
        .or_else(|| trimmed_pointer(entry, "/audioConferencing/tollNumber"))?;
    let conference_id = trimmed_field(entry, "onlineMeetingConferenceId")
        .or_else(|| trimmed_pointer(entry, "/onlineMeeting/conferenceId"))
        .or_else(|| trimmed_pointer(entry, "/audioConferencing/conferenceId"))?;
    let toll_free_number = trimmed_field(entry, "onlineMeetingTollFreeNumber")
        .or_else(|| trimmed_pointer(entry, "/onlineMeeting/tollFreeNumber"))
        .or_else(|| trimmed_pointer(entry, "/onlineMeeting/tollFreeNumbers/0"))
        .or_else(|| trimmed_pointer(entry, "/audioConferencing/tollFreeNumber"))
        .or_else(|| trimmed_pointer(entry, "/audioConferencing/tollFreeNumbers/0"));
    let dialin_url = trimmed_field(entry, "onlineMeetingDialInUrl")
        .and_then(|value| valid_https_url(&value))
        .or_else(|| trimmed_field(entry, "dialinUrl").and_then(|value| valid_https_url(&value)))
        .or_else(|| {
            trimmed_pointer(entry, "/onlineMeeting/dialinUrl")
                .and_then(|value| valid_https_url(&value))
        })
        .or_else(|| {
            trimmed_pointer(entry, "/audioConferencing/dialinUrl")
                .and_then(|value| valid_https_url(&value))
        });
    Some(DialIn {
        toll_number,
        conference_id,
        toll_free_number,
        dialin_url,
    })
}

pub struct Calendar<T: CardTransport = SessionCardTransport> {
    transport: T,
    url: String,
    create_url: String,
    prefer_classic: Arc<OnceCell<AtomicBool>>,
    mt_region: String,
}

/// In the 401 for a mailbox on an on-premises Exchange server, sent even when the token is valid.
const BACKEND_REFUSAL: &str = "Office365 backend request";

fn is_on_premises(settings: &Value) -> bool {
    let value = &settings["userPropertiesSettings"]["value"];
    let autodiscover = &value["autodiscoverSettings"];
    let online = |provider: &str| autodiscover[provider]["serverLocation"] == "Exchange Online";
    let timed_out =
        autodiscover["ews"]["mailboxDiscoverabilityError"]["errorCode"] == "TaskTimedOut";
    !(value["isOnCloud"] == true
        || autodiscover.is_null()
        || online("ews")
        || online("rest")
        || timed_out)
}

static ROUTE_CHOICES: LazyLock<Mutex<HashMap<Option<String>, Arc<OnceCell<AtomicBool>>>>> =
    LazyLock::new(Mutex::default);

fn shared_route_choice(tenant: Option<&str>) -> Arc<OnceCell<AtomicBool>> {
    ROUTE_CHOICES
        .lock()
        .unwrap()
        .entry(tenant.map(str::to_owned))
        .or_default()
        .clone()
}

fn backend_refused(response: &ApiResponse) -> bool {
    response.status == 401
        && text(&response.body, "message").is_some_and(|message| message.contains(BACKEND_REFUSAL))
}

impl Calendar<SessionCardTransport> {
    pub fn new(session: &Session) -> Self {
        Self::for_tenant(SessionCardTransport::new(session), session.tenant())
    }
}

impl<T: CardTransport> Calendar<T> {
    pub fn with_transport(transport: T, mt_region: &str) -> Self {
        Calendar {
            transport,
            prefer_classic: Arc::default(),
            url: format!(
                "https://teams.cloud.microsoft/api/mt/{mt_region}/v2.1/me/calendars/calendarView"
            ),
            create_url: format!(
                "https://teams.cloud.microsoft/api/mt/{mt_region}/beta/me/calendarEvents/privateMeeting/schedulingService/create"
            ),
            mt_region: mt_region.to_owned(),
        }
    }

    fn for_tenant(transport: T, tenant: Option<&str>) -> Self {
        Calendar {
            prefer_classic: shared_route_choice(tenant),
            ..Calendar::with_transport(transport, DEFAULT_MT_REGION)
        }
    }

    pub fn teams_event_url(&self, event_id: &str) -> String {
        format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/me/calendarEvents/{}",
            self.mt_region,
            crate::messages::encode(event_id)
        )
    }

    pub async fn calendar_view(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<CalendarEvent>> {
        let (answer, route) = self.fetch_view(start, end).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                &route,
                answer.body,
            )));
        }
        Ok(parse_calendar_events(&answer.body))
    }

    pub async fn view_response(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<ApiResponse> {
        Ok(self.fetch_view(start, end).await?.0)
    }

    async fn fetch_view(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<(ApiResponse, String)> {
        let url = format!(
            "{}?startDate={}&endDate={}",
            self.url,
            start.format(QUERY_TIME_FORMAT),
            end.format(QUERY_TIME_FORMAT)
        );
        let classic = format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/me/calendarEvents?StartDate={}&EndDate={}",
            self.mt_region,
            start.format(QUERY_TIME_FORMAT),
            end.format(QUERY_TIME_FORMAT),
        );
        let prefer_classic = self
            .prefer_classic
            .get_or_try_init(|| self.route_from_mailbox())
            .await
            .is_ok_and(|classic| classic.load(Ordering::Relaxed));
        let (first, fallback) = if prefer_classic {
            (classic, url)
        } else {
            (url, classic)
        };
        let response = self
            .transport
            .send(Request::get(first.clone()), spaces_scope())
            .await?;
        if !matches!(response.status, 403 | 404) && !backend_refused(&response) {
            return Ok((response, first));
        }
        match self
            .transport
            .send(Request::get(fallback.clone()), spaces_scope())
            .await
        {
            Ok(reply) if reply.is_success() => {
                match self.prefer_classic.get() {
                    Some(classic) => classic.store(!prefer_classic, Ordering::Relaxed),
                    None => {
                        let _ = self.prefer_classic.set(AtomicBool::new(!prefer_classic));
                    }
                }
                Ok((reply, fallback))
            }
            _ => Ok((response, first)),
        }
    }

    async fn route_from_mailbox(&self) -> Result<AtomicBool> {
        let url = format!(
            "https://teams.cloud.microsoft/api/mt/{}/beta/users/useraggregatesettings",
            self.mt_region
        );
        let body = serde_json::json!({"userPropertiesSettings": true});
        let request = with_headers(Request::with_body(Method::Post, url, body));
        let answer = self.transport.send(request, spaces_scope()).await?;
        ensure_success(&answer)?;
        Ok(AtomicBool::new(is_on_premises(&answer.body)))
    }
}

impl<T: CardTransport> Calendar<T> {
    pub async fn create_meet_now(&self, subject: &str) -> Result<String> {
        let body = serde_json::json!({
            "meetingType": "MeetNow",
            "isStreamEnabled": false,
            "subject": subject,
            "unhideChatThread": true,
        });
        let answer = self
            .transport
            .send(
                Request::with_body(Method::Post, &self.create_url, body),
                spaces_scope(),
            )
            .await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                &self.create_url,
                answer.body,
            )));
        }
        meet_now_join_url(&answer.body).ok_or_else(|| {
            Error::Session(session::Error::api(
                answer.status,
                &self.create_url,
                answer.body,
            ))
        })
    }
}

pub fn meet_now_join_url(body: &Value) -> Option<String> {
    let value = body.get("value")?;
    value
        .pointer("/links/join")
        .or_else(|| value.get("meetingUrl"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub fn parse_calendar_events(body: &Value) -> Vec<CalendarEvent> {
    let entries = body.get("value").unwrap_or(body);
    let mut events: Vec<CalendarEvent> = entries
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_event)
        .collect();
    events.sort_by_key(|event| (event.start, event.end));
    events
}

fn text(entry: &Value, key: &str) -> Option<String> {
    entry
        .get(key)?
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn flag(entry: &Value, key: &str) -> bool {
    entry.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn time(entry: &Value, key: &str) -> Option<DateTime<Utc>> {
    let text = entry.get(key)?.as_str()?;
    DateTime::parse_from_rfc3339(text)
        .map(|time| time.with_timezone(&Utc))
        .or_else(|_| {
            NaiveDateTime::parse_from_str(text, NAIVE_TIME_FORMAT).map(|time| time.and_utc())
        })
        .ok()
}

fn thread_id(entry: &Value) -> Option<String> {
    text(entry, "threadId").or_else(|| {
        let data: Value = serde_json::from_str(entry.get("skypeTeamsData")?.as_str()?).ok()?;
        text(&data, "cid")
    })
}

fn event_type(entry: &Value) -> Option<String> {
    text(entry, "eventType").or_else(|| text(entry, "type"))
}

fn is_series_master(entry: &Value) -> bool {
    event_type(entry)
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("seriesMaster"))
        || flag(entry, "isSeriesMaster")
}

fn last_modified(entry: &Value) -> Option<DateTime<Utc>> {
    time(entry, "lastModifiedTime").or_else(|| time(entry, "lastModifiedDateTime"))
}

fn time_zone(entry: &Value) -> Option<String> {
    text(entry, "eventTimeZone")
        .or_else(|| text(entry, "originalStartTimeZone"))
        .or_else(|| {
            entry
                .pointer("/start/timeZone")
                .and_then(Value::as_str)
                .filter(|zone| !zone.is_empty())
                .map(str::to_owned)
        })
}

fn sensitivity(entry: &Value) -> Option<String> {
    text(entry, "sensitivity")
        .map(|value| value.to_ascii_lowercase())
        .or_else(|| flag(entry, "isPrivate").then(|| "private".to_owned()))
}

fn response_type(entry: &Value) -> ResponseType {
    if flag(entry, "isOrganizer") {
        return ResponseType::Organizer;
    }
    let label = text(entry, "myResponseType").or_else(|| {
        let status = entry.get("responseStatus")?;
        status
            .as_str()
            .map(str::to_owned)
            .or_else(|| text(status, "response"))
    });
    match label.as_deref() {
        Some("Organizer") => ResponseType::Organizer,
        Some("Accepted") => ResponseType::Accepted,
        Some("TentativelyAccepted" | "Tentative") => ResponseType::Tentative,
        Some("Declined") => ResponseType::Declined,
        _ => ResponseType::NotResponded,
    }
}

fn categories(entry: &Value) -> Vec<String> {
    entry
        .get("categories")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

fn show_as(entry: &Value) -> ShowAs {
    // Teams writes "Oof", Graph "oof".
    match text(entry, "showAs")
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("free") => ShowAs::Free,
        Some("tentative") => ShowAs::Tentative,
        Some("oof") => ShowAs::OutOfOffice,
        Some("workingelsewhere") => ShowAs::WorkingElsewhere,
        _ => ShowAs::Busy,
    }
}

fn reminder(entry: &Value) -> Option<EventReminder> {
    if !entry.get("isReminderOn")?.as_bool()? {
        return Some(EventReminder::Off);
    }
    let minutes = entry.get("reminderMinutesBeforeStart")?.as_u64()?;
    Some(EventReminder::MinutesBefore(u32::try_from(minutes).ok()?))
}

fn allow_time_proposals(entry: &Value) -> Option<bool> {
    entry.get("allowNewTimeProposals")?.as_bool()
}

fn location_text(entry: &Value) -> Option<String> {
    text(entry, "locationDisplayName")
        .or_else(|| text(entry, "location"))
        .or_else(|| {
            entry
                .get("location")
                .and_then(|location| text(location, "displayName"))
        })
        .filter(|value| !value.is_empty())
}

fn body_preview_text(entry: &Value) -> Option<String> {
    text(entry, "bodyPreview")
        .or_else(|| text(entry, "bodyContent").map(|content| strip_html(&content)))
        .or_else(|| {
            entry
                .get("body")
                .and_then(|body| text(body, "content"))
                .map(|content| strip_html(&content))
        })
        .map(|preview| normalize_preview_whitespace(&preview))
        .map(|preview| truncate_preview(&preview))
        .filter(|value| !value.is_empty())
}

/// Full body as HTML: Teams MT `bodyContent` or Graph `body.content`.
/// Plain-text bodies are escaped and keep their line breaks.
fn body_html_text(entry: &Value) -> Option<String> {
    let (content, kind) = match text(entry, "bodyContent") {
        Some(content) => (content, text(entry, "bodyContentType")),
        None => {
            let body = entry.get("body")?;
            (text(body, "content")?, text(body, "contentType"))
        }
    };
    if content.trim().is_empty() {
        return None;
    }
    if kind.is_some_and(|kind| kind.eq_ignore_ascii_case("text")) {
        let escaped = content
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace('\n', "<br>");
        return Some(escaped);
    }
    Some(content)
}

fn attendee_response(label: &str) -> ResponseType {
    match label {
        "accepted" | "Accepted" => ResponseType::Accepted,
        "organizer" | "Organizer" => ResponseType::Organizer,
        "declined" | "Declined" => ResponseType::Declined,
        "tentativelyAccepted" | "TentativelyAccepted" | "tentative" | "Tentative" => {
            ResponseType::Tentative
        }
        _ => ResponseType::NotResponded,
    }
}

/// Attendee roster from Graph (`emailAddress{name,address}`) or Teams MT (`name`, `address`).
/// Rooms and equipment (`type: resource`) are not people and are left out, as in the Google roster.
pub fn attendees_from_entry(entry: &Value) -> Vec<EventAttendee> {
    let Some(list) = entry.get("attendees").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter(|attendee| {
            !attendee
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("resource"))
        })
        .filter_map(|attendee| {
            let address = attendee
                .pointer("/emailAddress/address")
                .and_then(Value::as_str)
                .or_else(|| attendee.get("address").and_then(Value::as_str))
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            let name = attendee
                .pointer("/emailAddress/name")
                .and_then(Value::as_str)
                .or_else(|| attendee.get("name").and_then(Value::as_str))
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .or_else(|| address.clone())?;
            let required = !attendee
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| !kind.eq_ignore_ascii_case("required"));
            Some(EventAttendee {
                name,
                address,
                response: attendee_response(attendee_response_label(attendee).unwrap_or("none")),
                required,
            })
        })
        .collect()
}

fn normalize_preview_whitespace(preview: &str) -> String {
    preview
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim()
        .to_owned()
}

pub fn strip_html(input: &str) -> String {
    let shown = schedule::without_hidden_parts(input);
    let mut out = String::with_capacity(shown.len());
    let mut in_tag = false;
    for character in shown.chars() {
        match character {
            '<' => {
                in_tag = true;
                // Keep a word break when tags sit flush against text (`</p><p>`).
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(character),
            _ => {}
        }
    }
    html_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        // Entity names and numeric references are short; only look ahead a bounded window
        // so a body full of bare ampersands stays linear.
        let window_end = after
            .char_indices()
            .nth(33)
            .map_or(after.len(), |(index, _)| index);
        if let Some(end) = after[..window_end].find(';')
            && let Some(decoded) = decode_entity(&after[..end])
        {
            out.push_str(&decoded);
            rest = &after[end + 1..];
            continue;
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    let named = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" | "#39" => "'",
        "nbsp" => " ",
        "ndash" => "–",
        "mdash" => "—",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "hellip" => "…",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "euro" => "€",
        "pound" => "£",
        _ => {
            let code = entity.strip_prefix('#')?;
            let value = if let Some(hex) = code.strip_prefix('x').or_else(|| code.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                code.parse::<u32>().ok()?
            };
            return char::from_u32(value).map(|character| character.to_string());
        }
    };
    Some(named.to_owned())
}

pub fn truncate_preview(preview: &str) -> String {
    // Long enough for a Teams peek agenda; UI scrolls instead of hard-clipping.
    const MAX_CHARS: usize = 4_000;
    let trimmed = preview.trim();
    if trimmed.chars().count() <= MAX_CHARS {
        return trimmed.to_owned();
    }
    let mut cut: String = trimmed.chars().take(MAX_CHARS).collect();
    cut.push('…');
    cut
}

fn series_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "occurrence" | "exception" | "seriesmaster"
    )
}

fn series_flag(entry: &Value) -> bool {
    if flag(entry, "isRecurring") || flag(entry, "isSeriesMaster") {
        return true;
    }
    if event_type(entry).as_deref().is_some_and(series_kind) {
        return true;
    }
    entry
        .get("seriesMasterId")
        .and_then(Value::as_str)
        .is_some()
        || entry
            .get("recurrence")
            .is_some_and(|value| !value.is_null())
}

fn series_master_id(entry: &Value) -> Option<String> {
    text(entry, "seriesMasterId").or_else(|| text(entry, "seriesMasterObjectId"))
}

fn attendee_response_label(attendee: &Value) -> Option<&str> {
    attendee
        .pointer("/status/response")
        .and_then(Value::as_str)
        .or_else(|| attendee.get("responseStatus").and_then(Value::as_str))
}

pub fn response_counts_from_attendees(entry: &Value) -> Option<AttendeeResponseCounts> {
    let attendees = entry.get("attendees")?.as_array()?;
    if attendees.is_empty() {
        return None;
    }
    let mut counts = AttendeeResponseCounts::default();
    for attendee in attendees {
        match attendee_response_label(attendee).unwrap_or("none") {
            "accepted" | "Accepted" | "organizer" | "Organizer" => counts.accepted += 1,
            "declined" | "Declined" => counts.declined += 1,
            "tentativelyAccepted" | "TentativelyAccepted" | "tentative" | "Tentative" => {
                counts.tentative += 1
            }
            _ => counts.not_responded += 1,
        }
    }
    Some(counts)
}

/// Merge Graph / detail fields into a calendar event without wiping list data.
pub fn apply_event_details(event: &mut CalendarEvent, entry: &Value) {
    let modified = last_modified(entry);
    if let (Some(current), Some(incoming)) = (event.last_modified, modified)
        && incoming < current
    {
        return;
    }
    if let Some(subject) = text(entry, "subject").filter(|value| !value.is_empty()) {
        event.subject = subject;
    }
    if entry.get("location").is_some() || entry.get("locationDisplayName").is_some() {
        event.location = location_text(entry);
    }
    if let Some(preview) = body_preview_text(entry) {
        event.body_preview = Some(preview);
    }
    if let Some(html) = body_html_text(entry) {
        event.body_html = Some(html);
    }
    if let Some(uid) = text(entry, "iCalUId")
        .or_else(|| text(entry, "iCalUid"))
        .or_else(|| text(entry, "iCalUID"))
    {
        event.ical_uid = Some(uid);
    }
    if let Some(modified) = modified {
        event.last_modified = Some(modified);
    }
    if let Some(zone) = time_zone(entry) {
        event.time_zone = Some(zone);
    }
    if let Some(sensitivity) = sensitivity(entry) {
        event.sensitivity = Some(sensitivity);
    }
    if let Some(cancelled) = entry.get("isCancelled").and_then(Value::as_bool) {
        event.cancelled = cancelled;
    }
    if let Some(kind) = event_type(entry) {
        event.series = event.series || series_kind(&kind);
        event.event_type = Some(kind);
    }
    if entry.get("showAs").is_some_and(Value::is_string) {
        event.show_as = show_as(entry);
    }
    if entry.get("categories").is_some_and(Value::is_array) {
        event.categories = categories(entry);
    }
    event.reminder = reminder(entry).or(event.reminder);
    event.allow_time_proposals = allow_time_proposals(entry).or(event.allow_time_proposals);
    if series_flag(entry) {
        event.series = true;
    }
    if is_series_master(entry) {
        event.is_series_master = true;
    }
    if let Some(master) = series_master_id(entry) {
        event.series_master_id = Some(master);
        event.series = true;
    }
    if entry.get("attendees").is_some_and(Value::is_array) {
        event.response_counts = response_counts_from_attendees(entry);
        event.attendees = attendees_from_entry(entry);
    }
    if let Some(name) = entry
        .pointer("/organizer/emailAddress/name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        event.organizer_name = Some(name.to_owned());
    }
    if let Some(address) = entry
        .pointer("/organizer/emailAddress/address")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        event.organizer_address = Some(address.to_owned());
    }
    if event.join_url.is_none() {
        if let Some(url) = entry
            .pointer("/onlineMeeting/joinUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| text(entry, "skypeTeamsMeetingUrl"))
            .or_else(|| text(entry, "joinUrl"))
        {
            event.join_url = Some(url);
            event.online = true;
        }
    }
    if let Some(parsed) = dial_in(entry) {
        match &mut event.dial_in {
            None => event.dial_in = Some(parsed),
            Some(existing) => {
                if existing.toll_free_number.is_none() {
                    existing.toll_free_number = parsed.toll_free_number;
                }
                if existing.dialin_url.is_none() {
                    existing.dialin_url = parsed.dialin_url;
                }
            }
        }
    }
}

/// Title and times of an event read from Graph. The calendar grid takes them from the listing, a
/// form that opens for an edit needs those of right now.
pub fn apply_event_schedule(event: &mut CalendarEvent, entry: &Value) {
    let moment = |key: &str| {
        let utc = entry.pointer(&format!("/{key}/timeZone"))?.as_str()? == "UTC";
        utc.then(|| time(entry.get(key)?, "dateTime")).flatten()
    };
    if let Some(subject) = text(entry, "subject") {
        event.subject = subject;
    }
    if let (Some(start), Some(end)) = (moment("start"), moment("end")) {
        event.start = start;
        event.end = end;
    }
}

fn parse_event(entry: &Value) -> Option<CalendarEvent> {
    let join_url = text(entry, "skypeTeamsMeetingUrl").or_else(|| text(entry, "joinUrl"));
    let (source, account_id, calendar_id, sources) = CalendarEvent::outlook_defaults();
    Some(CalendarEvent {
        object_id: text(entry, "objectId").or_else(|| text(entry, "id"))?,
        subject: text(entry, "subject").unwrap_or_default(),
        start: time(entry, "startTime")?,
        end: time(entry, "endTime")?,
        all_day: flag(entry, "isAllDayEvent") || flag(entry, "isAllDay"),
        cancelled: flag(entry, "isCancelled"),
        online: flag(entry, "isOnlineMeeting") || join_url.is_some(),
        join_url,
        thread_id: thread_id(entry),
        organizer_name: text(entry, "organizerName"),
        organizer_address: text(entry, "organizerAddress"),
        ical_uid: text(entry, "iCalUid")
            .or_else(|| text(entry, "iCalUId"))
            .or_else(|| text(entry, "iCalUID")),
        event_type: event_type(entry),
        is_series_master: is_series_master(entry),
        last_modified: last_modified(entry),
        time_zone: time_zone(entry),
        sensitivity: sensitivity(entry),
        response: response_type(entry),
        show_as: show_as(entry),
        dial_in: dial_in(entry),
        source,
        account_id,
        calendar_id,
        sources,
        location: location_text(entry),
        body_preview: body_preview_text(entry),
        body_html: body_html_text(entry),
        series: series_flag(entry),
        series_master_id: series_master_id(entry),
        response_counts: response_counts_from_attendees(entry),
        attendees: attendees_from_entry(entry),
        reminders: Vec::new(),
        source_link: None,
        web_link: None,
        calendar_name: None,
        categories: categories(entry),
        reminder: reminder(entry),
        allow_time_proposals: allow_time_proposals(entry),
        appointment: entry.get("isAppointment").and_then(Value::as_bool),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn join_info_carries_the_phone_dial_in_like_teams() {
        let entry = serde_json::json!({
            "onlineMeetingTollNumber": "+49 30 123456",
            "onlineMeetingConferenceId": "987654321",
        });
        let parsed = dial_in(&entry).expect("dial in");
        assert_eq!(
            join_info_text("https://teams.microsoft.com/l/meetup-join/x", Some(&parsed)),
            "Microsoft Teams meeting\nJoin: https://teams.microsoft.com/l/meetup-join/x\n\nDial in by phone\n+49 30 123456,,987654321#\nPhone conference ID: 987654321#"
        );
        assert_eq!(
            dial_in(&serde_json::json!({"onlineMeetingTollNumber": ""})),
            None
        );
        assert_eq!(
            join_info_text("https://x", None),
            "Microsoft Teams meeting\nJoin: https://x"
        );
        let with_all = serde_json::json!({
            "onlineMeetingTollNumber": "+1 555-010-2020",
            "onlineMeetingTollFreeNumber": "+1 800-555-0199",
            "onlineMeetingConferenceId": "482 910 334",
            "onlineMeetingDialInUrl": "https://dialin.teams.microsoft.com/example"
        });
        let full_dial_in = dial_in(&with_all).expect("full dial in");
        assert_eq!(
            join_info_text_with_details(
                Some("https://teams.microsoft.com/meet/234567890123"),
                Some("234567890123"),
                Some("kP9x2M"),
                Some(&full_dial_in)
            )
            .as_deref(),
            Some(
                "Microsoft Teams meeting\nJoin: https://teams.microsoft.com/meet/234567890123\nMeeting ID: 234 567 890 123\nPasscode: kP9x2M\n\nDial in by phone\n+1 555-010-2020,,482 910 334#\n+1 800-555-0199,,482 910 334#\nPhone conference ID: 482 910 334#\nFind a local number: https://dialin.teams.microsoft.com/example"
            )
        );
        assert_eq!(join_info_text_with_details(None, None, None, None), None);
    }

    #[test]
    fn details_bring_the_users_own_settings_and_keep_what_they_leave_out() {
        let mut event = CalendarEvent::default();
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "showAs": "oof",
                "isReminderOn": true,
                "reminderMinutesBeforeStart": 15,
                "categories": ["Blue category"],
                "allowNewTimeProposals": false,
            }),
        );
        let read = event.clone();
        assert_eq!(read.show_as, ShowAs::OutOfOffice);
        assert_eq!(read.reminder, Some(EventReminder::MinutesBefore(15)));
        assert_eq!(read.categories, ["Blue category"]);
        assert_eq!(read.allow_time_proposals, Some(false));
        apply_event_details(&mut event, &serde_json::json!({"bodyPreview": ""}));
        assert_eq!(event, read);
        apply_event_details(
            &mut event,
            &serde_json::json!({"isReminderOn": false, "reminderMinutesBeforeStart": 15}),
        );
        assert_eq!(event.reminder, Some(EventReminder::Off));
    }

    #[test]
    fn meet_now_join_url_prefers_the_join_link() {
        let body = serde_json::json!({"value": {
            "links": {"join": "https://teams.microsoft.com/l/meetup-join/19%3ameeting_a%40thread.v2/0"},
            "meetingUrl": "https://example.invalid/other",
        }});
        assert_eq!(
            meet_now_join_url(&body).as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_a%40thread.v2/0")
        );
        assert_eq!(meet_now_join_url(&serde_json::json!({"value": {}})), None);
    }

    use std::sync::Mutex;

    use chrono::{Duration, TimeZone};
    use session::Scope;

    use super::*;

    #[test]
    fn an_edit_opens_with_the_times_the_server_has_now() {
        let mut event = CalendarEvent {
            subject: "Old".into(),
            ..Default::default()
        };
        let entry = serde_json::json!({
            "subject": "Moved",
            "start": {"dateTime": "2026-12-24T09:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-24T10:30:00.0000000", "timeZone": "UTC"},
        });
        apply_event_schedule(&mut event, &entry);
        assert_eq!(event.subject, "Moved");
        assert_eq!(event.start.to_rfc3339(), "2026-12-24T09:00:00+00:00");
        assert_eq!(event.end.to_rfc3339(), "2026-12-24T10:30:00+00:00");
        // A time in another zone, or half an answer, changes nothing.
        let before = (event.start, event.end);
        let local = serde_json::json!({"start": {"dateTime": "2026-01-01T09:00:00", "timeZone": "W. Europe Standard Time"}});
        apply_event_schedule(&mut event, &local);
        assert_eq!((event.start, event.end), before);
    }

    #[test]
    fn rooms_are_not_attendees() {
        let entry = serde_json::json!({"attendees": [
            {"type": "required", "status": {"response": "accepted"},
             "emailAddress": {"name": "Mara Lindqvist", "address": "mara@example.com"}},
            {"type": "resource", "status": {"response": "accepted"},
             "emailAddress": {"name": "Room 4.01", "address": "room401@example.com"}},
        ]});
        let attendees = attendees_from_entry(&entry);
        assert_eq!(attendees.len(), 1);
        assert_eq!(attendees[0].name, "Mara Lindqvist");
    }

    struct Canned {
        statuses: Vec<u16>,
        body: Value,
        sent: Mutex<Vec<(Request, Scope)>>,
    }

    impl CardTransport for Canned {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            if request.url.ends_with("/beta/users/useraggregatesettings") {
                return Ok(ApiResponse {
                    status: 500,
                    body: Value::Null,
                    retry_after: None,
                });
            }
            let mut sent = self.sent.lock().unwrap();
            let status = self.statuses[sent.len()];
            sent.push((request, scope));
            Ok(ApiResponse {
                status,
                body: self.body.clone(),
                retry_after: None,
            })
        }
    }

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/calendar_view.json")).unwrap()
    }

    struct ByUrl {
        answer: fn(&str) -> Result<(u16, Value)>,
        sent: Mutex<Vec<(Request, Scope)>>,
    }

    impl CardTransport for ByUrl {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            let answer = (self.answer)(&request.url);
            self.sent.lock().unwrap().push((request, scope));
            answer.map(|(status, body)| ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    fn on_premises_mailbox(url: &str) -> Result<(u16, Value)> {
        Ok(if url.ends_with("/beta/users/useraggregatesettings") {
            (
                200,
                serde_json::json!({"userPropertiesSettings": {"value": {"autodiscoverSettings": {
                    "ews": {"serverLocation": ""},
                    "rest": {"serverLocation": ""},
                }}}}),
            )
        } else if url.contains("/beta/me/calendarEvents?") {
            (
                200,
                serde_json::from_str(include_str!(
                    "../tests/fixtures/classic_calendar_events.json"
                ))
                .unwrap(),
            )
        } else {
            (
                401,
                serde_json::json!({"message": "Failed to execute Office365 backend request"}),
            )
        })
    }

    const CLOUD_WEEK: &str = "https://teams.cloud.microsoft/api/mt/emea/v2.1/me/calendars/calendarView?startDate=2026-10-12T00:00:00Z&endDate=2026-10-19T00:00:00Z";
    const CLASSIC_WEEK: &str = "https://teams.cloud.microsoft/api/mt/emea/beta/me/calendarEvents?StartDate=2026-10-12T00:00:00Z&EndDate=2026-10-19T00:00:00Z";

    fn by_url(answer: fn(&str) -> Result<(u16, Value)>) -> ByUrl {
        let sent = Mutex::new(Vec::new());
        ByUrl { answer, sent }
    }

    fn calendar_by_url(answer: fn(&str) -> Result<(u16, Value)>) -> Calendar<ByUrl> {
        Calendar::with_transport(by_url(answer), "emea")
    }

    async fn load_week(calendar: &Calendar<ByUrl>) -> Result<Vec<CalendarEvent>> {
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        calendar
            .calendar_view(start, start + Duration::days(7))
            .await
    }

    fn urls_by_kind(calendar: &Calendar<ByUrl>) -> (Vec<String>, Vec<String>) {
        let sent = calendar.transport.sent.lock().unwrap();
        sent.iter()
            .map(|(request, _)| request.url.clone())
            .partition(|url| url.ends_with("/useraggregatesettings"))
    }

    #[tokio::test]
    async fn an_on_premises_week_comes_from_the_classic_calendar_without_asking_the_cloud_one() {
        let calendar = calendar_by_url(on_premises_mailbox);

        let events = load_week(&calendar).await.unwrap();

        assert_eq!(events.len(), 3);
        assert_eq!(events[0].object_id, "synthetic-event");
        let (_, calendar_urls) = urls_by_kind(&calendar);
        assert_eq!(calendar_urls, [CLASSIC_WEEK]);
    }

    #[tokio::test]
    async fn two_calendar_loads_ask_for_the_mailbox_settings_once() {
        let calendar = calendar_by_url(on_premises_mailbox);

        for _ in 0..2 {
            load_week(&calendar).await.unwrap();
        }

        let sent = calendar.transport.sent.lock().unwrap();
        let settings_requests: Vec<&(Request, Scope)> = sent
            .iter()
            .filter(|(request, _)| request.url.ends_with("/useraggregatesettings"))
            .collect();
        assert_eq!(settings_requests.len(), 1);
        let (request, scope) = settings_requests[0];
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/useraggregatesettings"
        );
        assert_eq!(
            request.body,
            Some(serde_json::json!({"userPropertiesSettings": true}))
        );
        assert_eq!(*scope, spaces_scope());
        assert_eq!(
            request.headers,
            with_headers(Request::get(String::new())).headers
        );
    }

    #[tokio::test]
    async fn a_failed_settings_lookup_leaves_the_load_on_the_cloud_route_and_the_next_one_asks_again()
     {
        let calendar = calendar_by_url(|url| {
            if url.ends_with("/useraggregatesettings") {
                Err(Error::Session(session::Error::Cdp("synthetic".into())))
            } else {
                Ok((200, fixture()))
            }
        });

        let first = load_week(&calendar).await;
        let second = load_week(&calendar).await;

        first.unwrap();
        second.unwrap();
        let (settings_urls, calendar_urls) = urls_by_kind(&calendar);
        assert_eq!(settings_urls.len(), 2);
        assert_eq!(calendar_urls, [CLOUD_WEEK, CLOUD_WEEK]);
    }

    #[tokio::test]
    async fn a_mailbox_in_exchange_online_loads_from_the_cloud_calendar_only() {
        let calendar = calendar_by_url(|url| {
            if url.ends_with("/useraggregatesettings") {
                Ok((
                    200,
                    serde_json::json!({"userPropertiesSettings": {"value": {"autodiscoverSettings": {
                        "ews": {"serverLocation": ""},
                        "rest": {"serverLocation": "Exchange Online"},
                    }}}}),
                ))
            } else {
                Ok((200, fixture()))
            }
        });

        load_week(&calendar).await.unwrap();

        let (_, calendar_urls) = urls_by_kind(&calendar);
        assert_eq!(calendar_urls, [CLOUD_WEEK]);
    }

    #[tokio::test]
    async fn a_learned_route_wins_over_the_mailbox_location() {
        let calendar = calendar_by_url(|url| {
            if url.contains("/beta/me/calendarEvents?") {
                Ok((404, Value::Null))
            } else if url.contains("/calendarView?") {
                Ok((200, fixture()))
            } else {
                on_premises_mailbox(url)
            }
        });

        load_week(&calendar).await.unwrap();
        load_week(&calendar).await.unwrap();

        let (_, calendar_urls) = urls_by_kind(&calendar);
        assert_eq!(calendar_urls, [CLASSIC_WEEK, CLOUD_WEEK, CLOUD_WEEK]);
    }

    #[test]
    fn a_settings_answer_tells_where_the_mailbox_is() {
        use serde_json::json;

        let answer = |is_on_cloud: bool, autodiscover: Value| {
            json!({"userPropertiesSettings": {"value": {
                "isOnCloud": is_on_cloud,
                "autodiscoverSettings": autodiscover,
            }}})
        };
        let at = |location: &str| json!({"serverLocation": location});
        let timed_out = || {
            json!({
                "serverLocation": "",
                "mailboxDiscoverabilityError": {"errorCode": "TaskTimedOut"},
            })
        };
        let cases = [
            ("no value", json!({"userPropertiesSettings": {}}), false),
            (
                "no autodiscoverSettings",
                json!({"userPropertiesSettings": {"value": {"isOnCloud": false}}}),
                false,
            ),
            (
                "null autodiscoverSettings",
                answer(false, Value::Null),
                false,
            ),
            (
                "ews in Exchange Online",
                answer(false, json!({"ews": at("Exchange Online"), "rest": at("")})),
                false,
            ),
            (
                "rest in Exchange Online",
                answer(false, json!({"ews": at(""), "rest": at("Exchange Online")})),
                false,
            ),
            (
                "not on cloud, ews timed out",
                answer(false, json!({"ews": timed_out()})),
                false,
            ),
            (
                "on cloud, empty server locations",
                answer(true, json!({"ews": at(""), "rest": at("")})),
                false,
            ),
            (
                "isOnCloud missing, discovery failed without a timeout",
                json!({"userPropertiesSettings": {"value": {"autodiscoverSettings": {
                    "ews": {"mailboxStatus": "Discoverable", "serverLocation": ""},
                    "rest": {
                        "mailboxStatus": "Unknown",
                        "serverLocation": "",
                        "mailboxDiscoverabilityError": {"errorCode": "CalendarEventsFetchFailed"},
                    },
                }}}}),
                true,
            ),
            (
                "empty server locations",
                answer(false, json!({"ews": at(""), "rest": at("")})),
                true,
            ),
            (
                "another server location",
                answer(false, json!({"rest": at("Somewhere Else")})),
                true,
            ),
            ("no providers", answer(false, json!({})), true),
            (
                "not on cloud, rest and substrate timed out",
                answer(
                    false,
                    json!({"ews": at(""), "rest": timed_out(), "substrate": timed_out()}),
                ),
                true,
            ),
            (
                "not on cloud, ews failed without a timeout",
                answer(
                    false,
                    json!({"ews": {
                        "serverLocation": "",
                        "mailboxDiscoverabilityError": {"errorCode": "AnotherError"},
                    }}),
                ),
                true,
            ),
            (
                "only substrate in Exchange Online",
                answer(false, json!({"substrate": at("Exchange Online")})),
                true,
            ),
            (
                "isOnCloud missing, ews timed out",
                json!({"userPropertiesSettings": {"value": {
                    "autodiscoverSettings": {"ews": timed_out()},
                }}}),
                false,
            ),
        ];

        for (case, settings, expected) in cases {
            assert_eq!(is_on_premises(&settings), expected, "{case}");
        }
    }

    #[test]
    fn events_are_parsed_and_sorted_by_start() {
        let events = parse_calendar_events(&fixture());
        assert_eq!(events.len(), 4);
        let offsite = &events[0];
        assert!(offsite.all_day);
        assert!(!offsite.online);
        assert_eq!(offsite.join_url, None);
        assert_eq!(offsite.thread_id, None);
        assert_eq!(offsite.response, ResponseType::NotResponded);
        let standup = &events[1];
        assert_eq!(standup.subject, "Team standup");
        assert_eq!(
            standup.start,
            Utc.with_ymd_and_hms(2026, 10, 12, 8, 30, 0).unwrap()
        );
        assert_eq!(standup.organizer_name.as_deref(), Some("Mara Lindqvist"));
        assert_eq!(
            standup.join_url.as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/19%3ameeting_demo1%40thread.v2/0")
        );
        assert!(standup.online);
        assert_eq!(standup.response, ResponseType::Accepted);
        assert_eq!(
            standup.thread_id.as_deref(),
            Some("19:meeting_demo1@thread.v2")
        );
        assert_eq!(standup.location.as_deref(), Some("Microsoft Teams Meeting"));
        assert_eq!(
            standup.body_preview.as_deref(),
            Some("Daily agenda and blockers")
        );
        assert!(standup.series);
        assert_eq!(
            standup.series_master_id.as_deref(),
            Some("evt-standup-master")
        );
        let counts = standup.response_counts.expect("counts");
        assert_eq!(counts.accepted, 2);
        assert_eq!(counts.declined, 1);
        assert_eq!(counts.not_responded, 2);
    }

    #[test]
    fn strip_html_flattens_markup_for_peek_preview() {
        assert_eq!(strip_html("<p>Hello&nbsp;<b>team</b></p>"), "Hello team");
        assert_eq!(strip_html("<p>NEUE</p><p>Agenda</p>"), "NEUE Agenda");
        assert_eq!(
            strip_html("<p>O&#8217;Brien &amp;lt;x&amp;gt;</p>"),
            "O’Brien &lt;x&gt;"
        );
        let outlook = concat!(
            "<html><head><meta charset=\"utf-8\">",
            "<style type=\"text/css\" style=\"display:none;\"> P {margin-top:0;} </style></head>",
            "<body><!-- p.x {color:red} --><style>.b > i {}</style><p>Agenda</p></body></html>",
        );
        assert_eq!(strip_html(outlook), "Agenda");
        assert_eq!(strip_html("<header>Plan</header> a <style>b"), "Plan a b");
        let style_in_comment = "<!-- <style> --><p>Agenda</p><style>p {}</style>é";
        assert_eq!(strip_html(style_in_comment), "Agenda é");
        let uppercase = "<HTML><HEAD>x</HEAD><STYLE>p {}</Style><P>İ Agenda</P></HTML>";
        assert_eq!(strip_html(uppercase), "İ Agenda");
        assert_eq!(strip_html("<header>Plan</header></head>"), "Plan");
        assert_eq!(truncate_preview(&"x".repeat(4_100)).chars().count(), 4_001);
    }

    #[test]
    fn apply_event_details_fills_missing_peek_fields() {
        let mut event = CalendarEvent {
            object_id: "a".into(),
            subject: "Old title".into(),
            start: Utc.with_ymd_and_hms(2026, 10, 12, 8, 30, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, 12, 9, 0, 0).unwrap(),
            ..Default::default()
        };
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "subject": "New title",
                "bodyPreview": "Notes",
                "location": {"displayName": "Room A"},
                "type": "seriesMaster",
                "seriesMasterId": "master",
                "attendees": [
                    {"status": {"response": "accepted"}},
                    {"status": {"response": "tentativelyAccepted"}},
                ],
                "onlineMeeting": {"joinUrl": "https://teams.microsoft.com/l/meetup-join/z"}
            }),
        );
        assert_eq!(event.subject, "New title");
        assert_eq!(event.body_preview.as_deref(), Some("Notes"));
        assert_eq!(event.location.as_deref(), Some("Room A"));
        assert!(event.series);
        assert_eq!(event.series_master_id.as_deref(), Some("master"));
        assert_eq!(
            event.join_url.as_deref(),
            Some("https://teams.microsoft.com/l/meetup-join/z")
        );
        let counts = event.response_counts.expect("counts");
        assert_eq!(counts.accepted, 1);
        assert_eq!(counts.tentative, 1);
    }

    #[test]
    fn parses_teams_ical_uid_and_body_content() {
        let events = parse_calendar_events(&serde_json::json!({
            "value": [{
                "objectId": "evt-1",
                "subject": "Standup",
                "startTime": "2026-11-09T11:00:00Z",
                "endTime": "2026-11-09T11:15:00Z",
                "iCalUID": "uid-from-teams",
                "bodyContent": "<p>NEUE TERMINE</p><p>Agenda</p>",
                "location": "Microsoft Teams-Besprechung"
            }]
        }));
        assert_eq!(events[0].ical_uid.as_deref(), Some("uid-from-teams"));
        assert_eq!(
            events[0].body_preview.as_deref(),
            Some("NEUE TERMINE Agenda")
        );
        assert_eq!(
            events[0].location.as_deref(),
            Some("Microsoft Teams-Besprechung")
        );
    }

    #[test]
    fn text_body_normalizes_lone_carriage_returns() {
        let mut event = CalendarEvent {
            object_id: "cr".into(),
            start: Utc.with_ymd_and_hms(2026, 10, 12, 8, 30, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, 12, 9, 0, 0).unwrap(),
            ..Default::default()
        };
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "body": {"contentType": "text", "content": "Line1\rLine2\r\nLine3"}
            }),
        );
        assert_eq!(event.body_html.as_deref(), Some("Line1<br>Line2<br>Line3"));
    }

    #[test]
    fn details_clear_a_removed_location_and_attendees() {
        let mut event = CalendarEvent {
            object_id: "stale".into(),
            location: Some("Room 1".into()),
            attendees: vec![EventAttendee {
                name: "Someone".into(),
                address: None,
                response: ResponseType::Accepted,
                required: true,
            }],
            response_counts: Some(AttendeeResponseCounts {
                accepted: 1,
                ..Default::default()
            }),
            ..Default::default()
        };
        apply_event_details(&mut event, &serde_json::json!({"subject": "kept"}));
        assert_eq!(event.location.as_deref(), Some("Room 1"));
        assert_eq!(event.attendees.len(), 1);
        apply_event_details(
            &mut event,
            &serde_json::json!({"location": {"displayName": ""}, "attendees": []}),
        );
        assert_eq!(event.location, None);
        assert!(event.attendees.is_empty());
        assert_eq!(event.response_counts, None);
    }

    #[test]
    fn apply_event_details_uses_body_content_when_preview_missing() {
        let mut event = CalendarEvent {
            object_id: "b".into(),
            start: Utc.with_ymd_and_hms(2026, 10, 12, 8, 30, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, 12, 9, 0, 0).unwrap(),
            ..Default::default()
        };
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "body": {"contentType": "html", "content": "<p>NEUE TERMINE!!!!!</p><p>Agenda</p>"},
                "attendees": [{"status": {"response": "accepted"}}]
            }),
        );
        assert_eq!(
            event.body_preview.as_deref(),
            Some("NEUE TERMINE!!!!! Agenda")
        );
        assert_eq!(
            event.body_html.as_deref(),
            Some("<p>NEUE TERMINE!!!!!</p><p>Agenda</p>")
        );
    }

    #[test]
    fn attendees_parse_graph_and_teams_shapes() {
        let mut event = CalendarEvent::default();
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "attendees": [
                    {"emailAddress": {"name": "Ada", "address": "ada@x.ch"},
                     "status": {"response": "accepted"}, "type": "required"},
                    {"name": "Bob", "address": "bob@x.ch",
                     "status": {"response": "NotResponded"}, "type": "Optional"},
                    {"address": "eve@x.ch", "status": {"response": "Declined"}}
                ]
            }),
        );
        let roster: Vec<_> = event
            .attendees
            .iter()
            .map(|a| (a.name.as_str(), a.response, a.required))
            .collect();
        assert_eq!(
            roster,
            vec![
                ("Ada", ResponseType::Accepted, true),
                ("Bob", ResponseType::NotResponded, false),
                ("eve@x.ch", ResponseType::Declined, true),
            ]
        );
    }

    #[test]
    fn plain_text_body_becomes_escaped_html() {
        let mut event = CalendarEvent::default();
        apply_event_details(
            &mut event,
            &serde_json::json!({"body": {"contentType": "text", "content": "a < b\r\nnext"}}),
        );
        assert_eq!(event.body_html.as_deref(), Some("a &lt; b<br>next"));
    }

    #[test]
    fn zone_less_times_and_embedded_thread_data_are_understood() {
        let events = parse_calendar_events(&fixture());
        let review = &events[2];
        assert_eq!(review.response, ResponseType::Tentative);
        assert_eq!(
            review.thread_id.as_deref(),
            Some("19:meeting_demo2@thread.v2")
        );
        assert_eq!(
            review.start,
            Utc.with_ymd_and_hms(2026, 10, 12, 13, 0, 0).unwrap()
        );
        assert!(events[3].cancelled);
    }

    #[test]
    fn the_organizer_and_appointment_flags_and_the_calendar_uid_are_read() {
        let body = serde_json::json!({"value": [{
            "objectId": "a",
            "startTime": "2026-10-12T08:30:00Z",
            "endTime": "2026-10-12T09:00:00Z",
            "isOrganizer": true,
            "isAppointment": true,
            "myResponseType": "Accepted",
            "iCalUid": "uid-a"
        }]});
        let events = parse_calendar_events(&body);
        assert_eq!(events[0].response, ResponseType::Organizer);
        assert_eq!(events[0].ical_uid.as_deref(), Some("uid-a"));
        assert_eq!(events[0].appointment, Some(true));
    }

    #[test]
    fn a_teams_private_flag_reads_as_private_sensitivity() {
        let entry = |id: &str, private: bool| {
            serde_json::json!({
                "objectId": id,
                "startTime": "2026-10-12T08:30:00Z",
                "endTime": "2026-10-12T09:00:00Z",
                "isPrivate": private
            })
        };
        let body = serde_json::json!({"value": [entry("a", true), entry("b", false)]});
        let events = parse_calendar_events(&body);
        assert_eq!(events[0].sensitivity.as_deref(), Some("private"));
        assert_eq!(events[1].sensitivity, None);
    }

    #[test]
    fn a_null_recurrence_is_no_series() {
        let body = serde_json::json!({"value": [{
            "objectId": "a",
            "startTime": "2026-10-12T08:30:00Z",
            "endTime": "2026-10-12T09:00:00Z",
            "type": "singleInstance",
            "recurrence": null
        }]});
        assert!(!parse_calendar_events(&body)[0].series);
    }

    #[test]
    fn series_master_is_read_from_the_flag_or_the_type() {
        let body = serde_json::json!({"value": [
            {
                "objectId": "a",
                "startTime": "2026-10-12T08:30:00Z",
                "endTime": "2026-10-12T09:00:00Z",
                "isSeriesMaster": true
            },
            {
                "objectId": "b",
                "startTime": "2026-10-12T08:30:00Z",
                "endTime": "2026-10-12T09:00:00Z",
                "eventType": "SeriesMaster"
            }
        ]});
        let events = parse_calendar_events(&body);
        assert!(events[0].series);
        assert!(events[0].is_series_master);
        assert_eq!(events[0].event_type, None);
        assert!(events[1].series);
        assert!(events[1].is_series_master);
        assert_eq!(events[1].event_type.as_deref(), Some("SeriesMaster"));
    }

    #[test]
    fn stale_details_do_not_overwrite_a_newer_event() {
        let current = Utc.with_ymd_and_hms(2026, 10, 12, 8, 0, 0).unwrap();
        let mut event = CalendarEvent {
            subject: "Current title".into(),
            cancelled: true,
            last_modified: Some(current),
            ..Default::default()
        };
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "subject": "Old title",
                "isCancelled": false,
                "lastModifiedDateTime": "2026-10-12T07:00:00Z",
                "bodyPreview": "Old notes",
            }),
        );
        assert_eq!(event.subject, "Current title");
        assert!(event.cancelled);
        assert_eq!(event.last_modified, Some(current));
        assert_eq!(event.body_preview, None);
    }

    #[test]
    fn calendar_details_parse_and_merge_into_events() {
        let mut event = CalendarEvent::default();
        apply_event_details(
            &mut event,
            &serde_json::json!({
                "iCalUId": "uid-details",
                "type": "seriesMaster",
                "lastModifiedDateTime": "2026-10-12T07:15:00Z",
                "originalStartTimeZone": "Europe/Zurich",
                "sensitivity": "Private",
                "isCancelled": true,
                "attendees": [
                    {"emailAddress": {"name": "Ada", "address": "ada@x.ch"},
                     "status": {"response": "accepted"}, "type": "required"}
                ]
            }),
        );
        assert_eq!(event.ical_uid.as_deref(), Some("uid-details"));
        assert_eq!(event.event_type.as_deref(), Some("seriesMaster"));
        assert!(event.series);
        assert!(event.is_series_master);
        assert_eq!(
            event.last_modified,
            Some(Utc.with_ymd_and_hms(2026, 10, 12, 7, 15, 0).unwrap())
        );
        assert_eq!(event.time_zone.as_deref(), Some("Europe/Zurich"));
        assert_eq!(event.sensitivity.as_deref(), Some("private"));
        assert!(event.cancelled);
        assert_eq!(event.attendees.len(), 1);
        assert_eq!(event.attendees[0].name, "Ada");
    }

    #[test]
    fn categories_are_read_in_order() {
        let body = serde_json::json!({"value": [
            {
                "objectId": "a",
                "startTime": "2026-10-12T08:30:00Z",
                "endTime": "2026-10-12T09:00:00Z",
                "categories": ["Orange category", "", "Travel"]
            },
            {"objectId": "b", "startTime": "2026-10-12T08:30:00Z", "endTime": "2026-10-12T09:00:00Z"}
        ]});
        let events = parse_calendar_events(&body);
        assert_eq!(events[0].categories, ["Orange category", "Travel"]);
        assert!(events[1].categories.is_empty());
    }

    #[test]
    fn the_free_busy_status_is_read_and_defaults_to_busy() {
        let entry = |show_as: &str| {
            serde_json::json!({
                "objectId": show_as,
                "startTime": "2026-10-12T08:30:00Z",
                "endTime": "2026-10-12T09:00:00Z",
                "showAs": show_as
            })
        };
        let body = serde_json::json!({"value": [entry("Free"), entry("Tentative"), entry("Oof"), entry("Unknown")]});
        let statuses: Vec<ShowAs> = parse_calendar_events(&body)
            .iter()
            .map(|event| event.show_as)
            .collect();
        assert_eq!(
            statuses,
            [
                ShowAs::Free,
                ShowAs::Tentative,
                ShowAs::OutOfOffice,
                ShowAs::Busy
            ]
        );
    }

    #[test]
    fn entries_without_an_id_or_times_are_skipped() {
        let body =
            serde_json::json!({"value": [{"subject": "x"}, {"objectId": "a", "subject": "y"}]});
        assert!(parse_calendar_events(&body).is_empty());
    }

    #[tokio::test]
    async fn classic_events_parse_and_the_next_refresh_reuses_the_working_route() {
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        let calendar = Calendar::with_transport(
            Canned {
                statuses: vec![403, 200, 200, 404, 200, 200],
                body: serde_json::from_str(include_str!(
                    "../tests/fixtures/classic_calendar_events.json"
                ))
                .unwrap(),
                sent: Mutex::new(Vec::new()),
            },
            "emea",
        );
        for _ in 0..4 {
            let events = calendar
                .calendar_view(start, start + Duration::days(7))
                .await
                .unwrap();
            assert_eq!(events.len(), 3);
            assert_eq!(events[0].object_id, "synthetic-event");
            assert_eq!(events[0].start, start + Duration::hours(9));
            assert_eq!(events[0].end, start + Duration::hours(10));
            let flags: Vec<(bool, bool)> = events
                .iter()
                .map(|event| (event.all_day, event.cancelled))
                .collect();
            assert_eq!(flags, [(false, false), (true, false), (false, true)]);
        }
        let classic: Vec<bool> = calendar
            .transport
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|(req, _)| req.url.contains("/beta/me/calendarEvents?"))
            .collect();
        assert_eq!(classic, [false, true, true, true, false, false]);
    }

    #[tokio::test]
    async fn classic_calendar_is_used_only_when_the_primary_route_is_unavailable() {
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        for (statuses, expected) in [
            (vec![403, 200], 200),
            (vec![404, 200], 200),
            (vec![403, 404], 403),
            (vec![401], 401),
            (vec![429], 429),
            (vec![500], 500),
        ] {
            let calls = statuses.len();
            let calendar = Calendar::with_transport(
                Canned {
                    statuses,
                    body: fixture(),
                    sent: Mutex::new(Vec::new()),
                },
                "emea",
            );
            let reply = calendar
                .view_response(start, start + Duration::days(7))
                .await
                .unwrap();
            assert_eq!(reply.status, expected);
            let sent = calendar.transport.sent.lock().unwrap();
            assert_eq!(sent.len(), calls);
            if calls == 2 {
                assert_eq!(
                    sent[1].0.url,
                    "https://teams.cloud.microsoft/api/mt/emea/beta/me/calendarEvents?StartDate=2026-10-12T00:00:00Z&EndDate=2026-10-19T00:00:00Z"
                );
                assert_eq!(sent[1].1, spaces_scope());
            }
        }
    }

    #[tokio::test]
    async fn a_backend_refusal_goes_to_the_classic_route_and_stays_there() {
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        let calendar = Calendar::with_transport(
            Canned {
                statuses: vec![401, 200, 200],
                body: serde_json::json!({
                    "message": "Failed to execute Office365 backend request GetCalendarViewRequest_User. Request Method: GET, Response Status Code: Unauthorized"
                }),
                sent: Mutex::new(Vec::new()),
            },
            "emea",
        );
        for _ in 0..2 {
            let reply = calendar
                .view_response(start, start + Duration::days(7))
                .await
                .unwrap();
            assert_eq!(reply.status, 200);
        }
        let classic: Vec<bool> = calendar
            .transport
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|(req, _)| req.url.contains("/beta/me/calendarEvents?"))
            .collect();
        assert_eq!(classic, [false, true, true]);
    }

    #[tokio::test]
    async fn any_other_401_is_returned_and_the_route_stays() {
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        let calendar = Calendar::with_transport(
            Canned {
                statuses: vec![401, 200],
                body: serde_json::json!({"message": "Unauthorized"}),
                sent: Mutex::new(Vec::new()),
            },
            "emea",
        );
        for expected in [401, 200] {
            let reply = calendar
                .view_response(start, start + Duration::days(7))
                .await
                .unwrap();
            assert_eq!(reply.status, expected);
        }
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|(req, _)| req.url.contains("/v2.1/")));
    }

    #[tokio::test]
    async fn calendars_of_one_tenant_share_the_settings_lookup_and_another_tenant_asks_again() {
        let calendar_of = |tenant| Calendar::for_tenant(by_url(on_premises_mailbox), Some(tenant));
        let first = calendar_of("shared-lookup-test-a");
        let second = calendar_of("shared-lookup-test-a");
        let other = calendar_of("shared-lookup-test-b");

        for calendar in [&first, &second, &other] {
            load_week(calendar).await.unwrap();
        }

        let settings_requests = [&first, &second, &other].map(|it| urls_by_kind(it).0.len());
        assert_eq!(settings_requests, [1, 0, 1]);
        assert_eq!(urls_by_kind(&second).1, [CLASSIC_WEEK]);
    }

    #[tokio::test]
    async fn a_failed_settings_lookup_is_not_stored_for_the_tenant() {
        let cases: [(&str, &str, fn(&str) -> Result<(u16, Value)>); 3] = [
            ("transport error", "failed-lookup-test-transport", |url| {
                if url.ends_with("/useraggregatesettings") {
                    Err(Error::Session(session::Error::Cdp("synthetic".into())))
                } else {
                    Ok((200, fixture()))
                }
            }),
            ("status 500", "failed-lookup-test-500", |url| {
                if url.ends_with("/useraggregatesettings") {
                    Ok((500, Value::Null))
                } else {
                    Ok((200, fixture()))
                }
            }),
            ("status 403 with a page", "failed-lookup-test-403", |url| {
                if url.ends_with("/useraggregatesettings") {
                    Ok((403, Value::String("<html>".into())))
                } else {
                    Ok((200, fixture()))
                }
            }),
        ];

        for (case, tenant, failing) in cases {
            let first = Calendar::for_tenant(by_url(failing), Some(tenant));
            let second = Calendar::for_tenant(by_url(on_premises_mailbox), Some(tenant));

            load_week(&first).await.expect(case);
            load_week(&second).await.expect(case);

            let (settings_urls, calendar_urls) = urls_by_kind(&second);
            assert_eq!(settings_urls.len(), 1, "{case}");
            assert_eq!(calendar_urls, [CLASSIC_WEEK], "{case}");
        }
    }

    #[tokio::test]
    async fn a_route_learned_after_a_failed_lookup_is_kept_without_asking_again() {
        let calendar = calendar_by_url(|url| {
            if url.ends_with("/useraggregatesettings") {
                Ok((500, Value::Null))
            } else {
                on_premises_mailbox(url)
            }
        });

        for _ in 0..3 {
            load_week(&calendar).await.unwrap();
        }

        let (settings_urls, calendar_urls) = urls_by_kind(&calendar);
        assert_eq!(settings_urls.len(), 1);
        assert_eq!(
            calendar_urls,
            [CLOUD_WEEK, CLASSIC_WEEK, CLASSIC_WEEK, CLASSIC_WEEK]
        );
    }

    struct SecondLookupHangs(std::sync::atomic::AtomicUsize);

    impl CardTransport for SecondLookupHangs {
        async fn send(&self, request: Request, _: Scope) -> Result<ApiResponse> {
            tokio::task::yield_now().await;
            let (status, body) = if request.url.ends_with("/useraggregatesettings") {
                if self.0.fetch_add(1, Ordering::Relaxed) > 0 {
                    std::future::pending::<()>().await;
                }
                (500, Value::Null)
            } else {
                on_premises_mailbox(&request.url)?
            };
            Ok(ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_load_keeps_its_events_without_waiting_for_another_lookup() {
        let calendar = Calendar::with_transport(SecondLookupHangs(Default::default()), "emea");
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        let load = || calendar.calendar_view(start, start + Duration::days(7));

        let first = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            tokio::select! {
                biased;
                first = load() => first,
                second = load() => second,
            }
        })
        .await;

        assert_eq!(
            first.expect("waited for the other lookup").unwrap().len(),
            3
        );
        assert_eq!(calendar.transport.0.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn calendar_view_gets_the_range_with_the_spaces_scope() {
        let calendar = Calendar::with_transport(
            Canned {
                statuses: vec![200],
                body: fixture(),
                sent: Mutex::new(Vec::new()),
            },
            "emea",
        );
        let start = Utc.with_ymd_and_hms(2026, 10, 12, 0, 0, 0).unwrap();
        let events = calendar
            .calendar_view(start, start + Duration::days(7))
            .await
            .unwrap();
        assert_eq!(events.len(), 4);
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/v2.1/me/calendars/calendarView?startDate=2026-10-12T00:00:00Z&endDate=2026-10-19T00:00:00Z"
        );
        assert_eq!(sent[0].1, spaces_scope());
    }

    #[test]
    fn format_meeting_id_groups_digits_and_handles_dashes_and_unicode_spaces() {
        assert_eq!(format_meeting_id("234567890123"), "234 567 890 123");
        assert_eq!(format_meeting_id("234-567-890-123"), "234 567 890 123");
        assert_eq!(
            format_meeting_id("234\u{00a0}567 890 123"),
            "234 567 890 123"
        );
        assert_eq!(format_meeting_id("12345"), "12345");
        assert_eq!(format_meeting_id("abc-def-ghi-jkl"), "abc-def-ghi-jkl");
    }

    #[test]
    fn dial_in_trims_fallbacks_validates_https_and_merges_event_details() {
        let entry = serde_json::json!({
            "onlineMeetingTollNumber": "   ",
            "onlineMeetingConferenceId": "  ",
            "onlineMeetingDialInUrl": "http://insecure.example/dialin",
            "onlineMeeting": {
                "tollNumber": " +49 30 5550100 ",
                "conferenceId": " 111 222 333 ",
                "tollFreeNumbers": [" +49 800 5550199 "],
                "dialinUrl": "https://dialin.teams.microsoft.com/abc"
            }
        });
        let parsed = dial_in(&entry).expect("graph fallback dial-in");
        assert_eq!(parsed.toll_number, "+49 30 5550100");
        assert_eq!(parsed.conference_id, "111 222 333");
        assert_eq!(parsed.toll_free_number.as_deref(), Some("+49 800 5550199"));
        assert_eq!(
            parsed.dialin_url.as_deref(),
            Some("https://dialin.teams.microsoft.com/abc")
        );

        // Hostless https:// URL is rejected.
        let bad_url = serde_json::json!({
            "onlineMeetingTollNumber": "+1 555-0100",
            "onlineMeetingConferenceId": "999 000",
            "onlineMeetingDialInUrl": "https://"
        });
        assert!(dial_in(&bad_url).unwrap().dialin_url.is_none());

        // Empty DialIn fields do not emit broken clipboard lines.
        let empty = DialIn {
            toll_number: "   ".into(),
            conference_id: "".into(),
            toll_free_number: None,
            dialin_url: None,
        };
        assert_eq!(
            join_info_text_with_details(None, None, None, Some(&empty)),
            None
        );

        // apply_event_details fills missing optional fields on an existing DialIn.
        let mut event = CalendarEvent {
            dial_in: Some(DialIn {
                toll_number: "+49 30 5550100".into(),
                conference_id: "111 222 333".into(),
                toll_free_number: None,
                dialin_url: None,
            }),
            ..Default::default()
        };
        apply_event_details(&mut event, &entry);
        let enriched = event.dial_in.unwrap();
        assert_eq!(
            enriched.toll_free_number.as_deref(),
            Some("+49 800 5550199")
        );
        assert_eq!(
            enriched.dialin_url.as_deref(),
            Some("https://dialin.teams.microsoft.com/abc")
        );
    }
}
