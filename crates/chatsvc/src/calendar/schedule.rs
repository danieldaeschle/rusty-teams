use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde_json::{Value, json};
use session::{GRAPH, Method, Request, Scope};

use super::{Calendar, EventReminder, Repeat, ShowAs, body_html_text};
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
    /// The last day of a series. `None` goes on without an end.
    pub repeat_until: Option<NaiveDate>,
    /// IANA name of the zone the user picked for the times, `None` for their own.
    pub picked_zone: Option<String>,
}

impl Default for EventOptions {
    fn default() -> Self {
        EventOptions {
            all_day: false,
            teams_meeting: true,
            reminder: None,
            categories: Vec::new(),
            private: false,
            repeat_until: None,
            picked_zone: None,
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
    /// Days `date` is ahead of the date the user picked.
    fn days_ahead(&self, date: NaiveDate) -> i64 {
        (date - self.local_start.date()).num_days() + self.day_shift
    }

    /// The series as it is in a zone where the first meeting is on `start`.
    pub(crate) fn repeat_from(&self, start: NaiveDate) -> Repeat {
        self.repeat.shifted(self.days_ahead(start))
    }

    /// The series and its last day in UTC, for a calendar that gets the times in UTC.
    pub fn repeat_in_utc(&self) -> (Repeat, Option<NaiveDate>) {
        let start = self.start.date_naive();
        (self.repeat_from(start), self.repeat_until_in_utc())
    }

    pub(crate) fn repeat_until_in_utc(&self) -> Option<NaiveDate> {
        let shift = chrono::Duration::days(self.days_ahead(self.start.date_naive()));
        self.options.repeat_until.map(|until| until + shift)
    }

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

/// The mailbox zone an event is written in. `None` when the mailbox has none that Graph takes: an
/// all-day event is in the computer's zone then, and any other one in UTC.
pub fn graph_zone(mailbox_zone: Option<&str>) -> Option<&str> {
    mailbox_zone.filter(|name| *name != UNNAMED_TIME_ZONE)
}

fn graph_time(event: &NewEvent, local: NaiveDateTime, utc: DateTime<Utc>) -> Value {
    if event.options.all_day {
        // Graph wants midnights. In a zone other than the mailbox's the day would be moved.
        let time_zone = graph_zone(event.time_zone_name.as_deref())
            .map(str::to_owned)
            .or_else(|| iana_time_zone::get_timezone().ok())
            .unwrap_or_else(|| TIME_ZONE.to_owned());
        return json!({
            "dateTime": local.format(GRAPH_TIME_FORMAT).to_string(),
            "timeZone": time_zone,
        });
    }
    match graph_zone(event.time_zone_name.as_deref()) {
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

fn recurrence(event: &NewEvent) -> Option<Value> {
    // Like the start in `graph_time`: without a zone name the times are in UTC.
    let in_utc = graph_zone(event.time_zone_name.as_deref()).is_none() && !event.options.all_day;
    let (start, until) = match in_utc {
        true => (event.start.date_naive(), event.repeat_until_in_utc()),
        false => (
            event.local_start.date(),
            // The user picked the day on their own calendar, like the first one.
            event
                .options
                .repeat_until
                .map(|until| until + chrono::Duration::days(event.day_shift)),
        ),
    };
    let pattern = event.repeat_from(start).graph_pattern(start)?;
    let mut range = json!({
        "type": "noEnd",
        "startDate": start.format(GRAPH_DATE_FORMAT).to_string(),
    });
    if let Some(until) = until {
        range["type"] = json!("endDate");
        range["endDate"] = json!(until.format(GRAPH_DATE_FORMAT).to_string());
    }
    Some(json!({"pattern": pattern, "range": range}))
}

fn set_reminder(body: &mut Value, reminder: Option<EventReminder>) {
    match reminder {
        Some(EventReminder::Off) => body["isReminderOn"] = json!(false),
        Some(EventReminder::MinutesBefore(minutes)) => {
            body["isReminderOn"] = json!(true);
            body["reminderMinutesBeforeStart"] = json!(minutes);
        }
        None => {}
    }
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
    set_reminder(&mut body, options.reminder);
    if !options.categories.is_empty() {
        body["categories"] = json!(options.categories);
    }
    if options.private {
        body["sensitivity"] = json!("private");
    }
    if let Some(recurrence) = recurrence(event) {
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

/// Teams opens and closes the join block of a meeting body with a line of underscores.
const JOIN_BLOCK_MARKER: &str = "________________";

/// Long enough to be Teams' line and not a separator of the organizer.
const LONG_LINE: &str = "________________________________";

/// Parts of every Teams link, also inside a Safe Links address and in the government clouds.
const TEAMS_HOSTS: [&str; 3] = [
    "teams.microsoft.",
    "teams.live.com",
    "teams.cloud.microsoft",
];

/// What sets a join link apart from links to a chat or to the meeting options.
const JOIN_PATHS: [&str; 3] = ["meetup-join", "/meet/", "%2fmeet%2f"];

/// Part of the long join links, which people don't write into an agenda.
const FULL_JOIN_PATH: &str = "/meetup-join/";

/// The Teams join links in `html` in order, each from its host on, with the host's position.
fn join_links(html: &str) -> Vec<(usize, &str)> {
    let lowercase = html.to_ascii_lowercase();
    let mut links: Vec<_> = TEAMS_HOSTS
        .iter()
        .flat_map(|host| lowercase.match_indices(host))
        .map(|(at, _)| {
            let rest = &html[at..];
            let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>');
            (at, &rest[..rest.find(ends).unwrap_or(rest.len())])
        })
        .filter(|(_, link)| {
            let link = link.to_ascii_lowercase();
            JOIN_PATHS.iter().any(|path| link.contains(path))
        })
        .collect();
    links.sort_unstable();
    links
}

/// Whether no join link of `html` is lost when only `tail` of it is kept.
fn keeps_all_join_links(html: &str, tail: &str) -> bool {
    let targets = |html| {
        join_links(html)
            .into_iter()
            .map(|(_, link)| super::html_entities(link))
            .collect::<Vec<_>>()
    };
    let kept = targets(tail);
    targets(html).iter().all(|link| kept.contains(link))
}

/// The organizer's own text of an event body, and the HTML with the join information, which an
/// edit puts back so the join link, meeting ID and dial-in stay in the invitation. That is the
/// bare link [`new_event_body_with_join`] ends the body with, or Teams' join block.
pub fn split_event_body(html: &str) -> (String, Option<String>) {
    let text = html_to_text(html);
    let block = join_block_start(html);
    if let Some((own, link)) = split_bare_join_link(&text)
        && ends_with_only(html, block, link)
    {
        let tail = format!("<br>{}", text_to_html(link));
        return (own.to_owned(), Some(tail));
    }
    if let Some(start) = block {
        return (html_to_text(&html[..start]), Some(html[start..].to_owned()));
    }
    match unmarked_block(html) {
        Some(block) => (
            String::new(),
            Some(format!("<div>{LONG_LINE}</div>{block}")),
        ),
        None => (text, None),
    }
}

/// The organizer's own text of an event body for another meeting, which gets its own join link.
pub fn reusable_event_text(html: &str) -> String {
    let (text, join_information) = split_event_body(html);
    if join_information.is_some() && !text.is_empty() {
        return text;
    }
    if let Some(start) = later_block_start(html) {
        return html_to_text(&html[..start]);
    }
    if join_information.is_some() {
        return String::new();
    }
    let own_lines: Vec<&str> = text
        .lines()
        .take_while(|line| !line.contains(LONG_LINE) && !line.contains(FULL_JOIN_PATH))
        .collect();
    own_lines.join("\n").trim_end().to_owned()
}

/// Where the join block starts when the organizer's text has join links of its own.
fn later_block_start(html: &str) -> Option<usize> {
    join_links(html)
        .into_iter()
        .find_map(|(host, _)| marked_block_start(html, host))
}

/// The content of a body that is only Teams' join block. Without own text Teams leaves out the
/// line of underscores before it. The block has at most a title and a label before its join link
/// and Teams' help or options link after it; with more text in front, some of it may be the
/// organizer's.
fn unmarked_block(html: &str) -> Option<&str> {
    let (host, _) = *join_links(html).first()?;
    let lowercase = html.to_ascii_lowercase();
    let from_teams = ["aka.ms/jointeamsmeeting", "/meetingoptions"]
        .iter()
        .any(|link| lowercase[host..].contains(link));
    let before = html_to_text(&html[..join_link_start(html, host)]);
    let lines = before.lines().filter(|line| !line.trim().is_empty());
    if !from_teams || lines.count() > 2 {
        return None;
    }
    let start = lowercase[..host]
        .find("<body")
        .and_then(|body| Some(body + lowercase[body..host].find('>')? + 1));
    Some(&html[start.unwrap_or(0)..])
}

/// Where the link with its host at `host` starts: at its tag, or at the address in plain text.
fn join_link_start(html: &str, host: usize) -> usize {
    let before = &html[..host];
    match before.rfind('<') {
        Some(tag) if !before[tag..].contains('>') => tag,
        _ => before.rfind("https://").unwrap_or(host),
    }
}

/// Whether the body's first join link is the bare `link` it ends with, and no other link follows
/// the line of underscores at `block`. Otherwise that line opens a real join block.
fn ends_with_only(html: &str, block: Option<usize>, link: &str) -> bool {
    let Some((host, _)) = join_links(html).first().copied() else {
        return false;
    };
    let start = join_link_start(html, host);
    let other_link = block.is_some_and(|block| {
        html.get(block..start)
            .is_none_or(|between| between.to_ascii_lowercase().contains("</a"))
    });
    !other_link && html_to_text(&html[start..]).trim() == link
}

/// The last line of underscores before the first join link. Earlier lines are separators in the
/// organizer's own text.
fn join_block_start(html: &str) -> Option<usize> {
    let (host, _) = *join_links(html).first()?;
    marked_block_start(html, host)
}

/// Where the last line of underscores before the join link at `host` starts.
fn marked_block_start(html: &str, host: usize) -> Option<usize> {
    let line_end = html[..host].rfind(JOIN_BLOCK_MARKER)? + JOIN_BLOCK_MARKER.len();
    let marker = html[..line_end].trim_end_matches('_').len();
    let own_element = html[..marker]
        .rfind("<div")
        .filter(|start| html_to_text(&html[*start..marker]).is_empty());
    Some(own_element.unwrap_or(marker))
}

fn split_bare_join_link(text: &str) -> Option<(&str, &str)> {
    let (own, last) = text.rsplit_once('\n').unwrap_or(("", text));
    let link = last.trim();
    let is_join_link = link.starts_with("https://")
        && !link.contains(char::is_whitespace)
        && !join_links(link).is_empty();
    is_join_link.then(|| (own.trim_end(), link))
}

/// The elements that stand on lines of their own.
const LINE_TAGS: [&str; 10] = ["p", "div", "li", "tr", "h1", "h2", "h3", "h4", "h5", "h6"];

/// What a page never shows, from the start of each part to its end.
const HIDDEN_PARTS: [(&str, &str); 3] = [
    ("<head", "</head>"),
    ("<style", "</style>"),
    ("<!--", "-->"),
];

fn starts_part(html: &str, open: &str) -> bool {
    html.strip_prefix(open).is_some_and(|rest| {
        open == "<!--" || rest.starts_with(|next: char| next == '>' || next.is_ascii_whitespace())
    })
}

/// Where the hidden part that starts at `start` ends. `lowercase` is the whole text.
fn hidden_end(
    lowercase: &str,
    start: usize,
    last_closes: &[Option<usize>; HIDDEN_PARTS.len()],
) -> Option<usize> {
    let rest = &lowercase[start..];
    let part = HIDDEN_PARTS
        .iter()
        .position(|(open, _)| starts_part(rest, open))?;
    // Parts that are never closed would each search the rest of a long text.
    last_closes[part].filter(|last| *last > start)?;
    let (_, close) = HIDDEN_PARTS[part];
    Some(start + rest.find(close)? + close.len())
}

/// `html` without its head, styles and comments.
pub(super) fn without_hidden_parts(html: &str) -> String {
    let lowercase = html.to_ascii_lowercase();
    let last_closes = HIDDEN_PARTS.map(|(_, close)| lowercase.rfind(close));
    let mut shown = String::with_capacity(html.len());
    let mut position = 0;
    while let Some(offset) = html[position..].find('<') {
        let tag = position + offset;
        shown.push_str(&html[position..tag]);
        position = hidden_end(&lowercase, tag, &last_closes).unwrap_or_else(|| {
            shown.push('<');
            tag + 1
        });
    }
    shown.push_str(&html[position..]);
    shown
}

fn has_open_line(text: &str) -> bool {
    text.rsplit('\n')
        .next()
        .is_some_and(|line| !line.trim().is_empty())
}

fn html_to_text(html: &str) -> String {
    let shown = without_hidden_parts(html);
    let mut text = String::with_capacity(shown.len());
    let mut tag = String::new();
    let mut in_tag = false;
    for character in shown.chars() {
        match character {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let name = tag
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let closing = tag.starts_with('/');
                let own_line = LINE_TAGS.contains(&name.as_str());
                let cell_end = closing && matches!(name.as_str(), "td" | "th");
                if name == "br" || (own_line && (closing || has_open_line(&text))) {
                    text.push('\n');
                } else if cell_end && !text.ends_with(char::is_whitespace) {
                    text.push(' ');
                }
            }
            _ if in_tag => tag.push(character),
            // A line break in the source is only a space.
            '\n' | '\r' => {
                if !text.ends_with(char::is_whitespace) {
                    text.push(' ');
                }
            }
            _ => text.push(character),
        }
    }
    let decoded = super::html_entities(&text);
    let lines: Vec<&str> = decoded.lines().map(str::trim_end).collect();
    let mut joined = String::new();
    let mut blank_run = 0;
    for line in lines {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        joined.push_str(line);
        joined.push('\n');
    }
    joined.trim().to_owned()
}

fn text_to_html(text: &str) -> String {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    format!(
        "<div>{}</div>",
        escaped.lines().collect::<Vec<_>>().join("<br>")
    )
}

/// The people of the form with their role. Rooms are left out: the form only adds them.
fn people_of(event: &NewEvent) -> Vec<(String, &'static str)> {
    let with_role = |people: &[Attendee], role: &'static str| -> Vec<(String, &'static str)> {
        people
            .iter()
            .map(|person| (person.address.to_lowercase(), role))
            .collect()
    };
    let mut people = with_role(&event.attendees, "required");
    people.extend(with_role(&event.optional_attendees, "optional"));
    people.sort();
    people
}

fn graph_attendee_address(attendee: &Value) -> Option<String> {
    attendee
        .pointer("/emailAddress/address")
        .and_then(Value::as_str)
        .filter(|address| !address.is_empty())
        .map(str::to_lowercase)
}

/// The server's attendee list with the form's changes applied: people the form never showed
/// (rooms, entries without an address) and everyone kept stay exactly as they were, including
/// optional ones; removed people go, added people come in as required. Someone the form opened with
/// who is gone from the server was removed elsewhere and stays removed.
fn merged_attendees(original: &NewEvent, edited: &NewEvent, server: &[Value]) -> Value {
    let shown = people_of(original);
    let kept = people_of(edited);
    let role_in = |people: &[(String, &'static str)], address: &str| {
        let found = people.iter().find(|(known, _)| known == address);
        found.map(|(_, role)| *role)
    };
    let mut merged: Vec<Value> = server
        .iter()
        .filter(|attendee| match graph_attendee_address(attendee) {
            Some(address) => {
                role_in(&shown, &address).is_none() || role_in(&kept, &address).is_some()
            }
            None => true,
        })
        .map(|attendee| {
            let moved = graph_attendee_address(attendee).and_then(|address| {
                let role = role_in(&kept, &address)?;
                (role_in(&shown, &address)? != role).then(|| json!(role))
            });
            json!({
                "type": moved
                    .or_else(|| attendee.get("type").cloned())
                    .unwrap_or_else(|| json!("required")),
                "emailAddress": attendee.get("emailAddress").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let on_server: Vec<String> = server.iter().filter_map(graph_attendee_address).collect();
    let invited = [
        (&edited.attendees, "required"),
        (&edited.optional_attendees, "optional"),
        (&edited.rooms, "resource"),
    ];
    for (attendees, role) in invited {
        for attendee in attendees {
            let address = attendee.address.to_lowercase();
            if role_in(&shown, &address).is_none() && !on_server.contains(&address) {
                merged.push(json!({
                    "type": role,
                    "emailAddress": {"address": attendee.address, "name": attendee.name},
                }));
            }
        }
    }
    Value::Array(merged)
}

fn has_body(entry: &Value) -> bool {
    [entry.get("bodyContent"), entry.pointer("/body/content")]
        .iter()
        .any(|content| content.is_some_and(Value::is_string))
}

/// The HTML to put after edited details. None when replacing the body could lose something: it
/// could not be read, its text is no longer what the form opened with, a join link sits outside
/// the part that is put back, or an online meeting has no such part.
fn join_tail(original: &NewEvent, current: &Value) -> Option<String> {
    if !has_body(current) {
        return None;
    }
    let html = body_html_text(current).unwrap_or_default();
    let (text, tail) = split_event_body(&html);
    let online = current.get("isOnlineMeeting").and_then(Value::as_bool) == Some(true);
    if text != original.details.trim() || (online && tail.is_none()) {
        return None;
    }
    let tail = tail.unwrap_or_default();
    keeps_all_join_links(&html, &tail).then_some(tail)
}

/// Graph PATCH body with only what the edit changed. `current` is the event from
/// [`Calendar::event_for_update`], so the join block and attendee roles are the server's own.
/// None when `current` is not enough to replace the edited details or people without losing data.
/// Times go out like those of a new meeting.
pub fn event_update_body(original: &NewEvent, edited: &NewEvent, current: &Value) -> Option<Value> {
    let mut patch = json!({});
    if edited.subject != original.subject {
        patch["subject"] = json!(edited.subject);
    }
    // A series repeats in the zone of its start, so a meeting that starts to repeat gets its times
    // in the mailbox zone even when they are the same.
    let starts_repeating = edited.repeat != original.repeat && edited.repeat != Repeat::Never;
    if starts_repeating || edited.start != original.start {
        patch["start"] = graph_time(edited, edited.local_start, edited.start);
    }
    if starts_repeating || edited.end != original.end {
        patch["end"] = graph_time(edited, edited.local_end, edited.end);
    }
    if edited.show_as != original.show_as {
        patch["showAs"] = json!(edited.show_as.graph_value());
    }
    if people_of(edited) != people_of(original) || !edited.rooms.is_empty() {
        let on_server = current.get("attendees").and_then(Value::as_array)?;
        if on_server.is_empty() && !people_of(original).is_empty() {
            return None;
        }
        patch["attendees"] = merged_attendees(original, edited, on_server);
    }
    if edited.location != original.location || !edited.rooms.is_empty() {
        patch["location"] = json!({"displayName": ""});
        set_locations(&mut patch, edited);
        if patch.get("locations").is_some() {
            patch.as_object_mut()?.remove("location");
        }
    }
    if edited.options.reminder != original.options.reminder {
        set_reminder(&mut patch, edited.options.reminder);
    }
    if edited.options.categories != original.options.categories {
        patch["categories"] = json!(edited.options.categories);
    }
    if edited.details.trim() != original.details.trim() {
        let tail = join_tail(original, current)?;
        let content = text_to_html(edited.details.trim()) + &tail;
        patch["body"] = json!({"contentType": "html", "content": content});
    }
    if edited.repeat != original.repeat {
        patch["recurrence"] = recurrence(edited).unwrap_or(Value::Null);
    }
    Some(patch)
}

/// Graph PATCH body for a series whose occurrence at `from` was dragged to `to`: the master keeps its
/// date and takes `to`'s time of day in the series' own zone, so it keeps its wall-clock time across
/// clock changes. None when the master cannot be read or `to` is another day in that zone, which the
/// series pattern does not allow.
pub fn series_move_body(master: &Value, from: DateTime<Utc>, to: DateTime<Utc>) -> Option<Value> {
    let name = master.get("originalStartTimeZone")?.as_str()?;
    let zone = crate::ical::resolve_tzid(name)?;
    let mut read = super::CalendarEvent::default();
    super::apply_event_schedule(&mut read, master);
    let to = to.with_timezone(&zone).naive_local();
    if read.end <= read.start || to.date() != from.with_timezone(&zone).date_naive() {
        return None;
    }
    // On the clock, not elapsed: the master itself can cross a clock change.
    let (start, end) = (
        read.start.with_timezone(&zone).naive_local(),
        read.end.with_timezone(&zone).naive_local(),
    );
    let new = start.date().and_time(to.time());
    let time = |local: NaiveDateTime| json!({"dateTime": local.format(GRAPH_TIME_FORMAT).to_string(), "timeZone": name});
    Some(json!({"start": time(new), "end": time(new + (end - start))}))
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
const EVENT_DETAIL_SELECT: &str = "id,subject,body,bodyPreview,location,attendees,type,seriesMasterId,isOnlineMeeting,onlineMeeting,organizer,isAllDay,isCancelled,iCalUId,lastModifiedDateTime,originalStartTimeZone,sensitivity,showAs,isReminderOn,reminderMinutesBeforeStart,categories,allowNewTimeProposals,start,end";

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
    if let (Some(label), Some(map)) = (teams.get("sensitivityLabelId"), graph.as_object_mut()) {
        map.insert("sensitivityLabelId".into(), label.clone());
    }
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
        self.end_event(event_id, ical_uid, None).await
    }

    /// Calls off a meeting the user organizes: everybody invited gets the cancellation with `note`.
    pub async fn cancel_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        note: &str,
    ) -> Result<()> {
        self.end_event(event_id, ical_uid, Some(note)).await
    }

    async fn end_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        cancel_note: Option<&str>,
    ) -> Result<()> {
        let answer = self.send_end(event_id, cancel_note).await?;
        if answer.is_success() {
            return Ok(());
        }
        let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) else {
            return Err(api_error(answer, &event_item_url(event_id)));
        };
        let graph_id = self.graph_event_id(ical_uid).await?;
        let retried = self.send_end(&graph_id, cancel_note).await?;
        if retried.is_success() {
            return Ok(());
        }
        Err(api_error(retried, &event_item_url(&graph_id)))
    }

    /// The event an edit changes, with the Graph id the PATCH goes to. Read from Graph, because
    /// the attendees are written back in Graph's shape; only a body Graph leaves empty (it does
    /// for some occurrences) comes from Teams.
    pub async fn event_for_update(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
    ) -> Result<(String, Value)> {
        let mut graph_id = event_id.to_owned();
        let mut answer = self.fetch_event(&graph_id).await?;
        if let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) {
            graph_id = self.graph_event_id(ical_uid).await?;
            answer = self.fetch_event(&graph_id).await?;
        }
        if !answer.is_success() {
            return Err(api_error(answer, &event_details_url(&graph_id)));
        }
        let mut current = answer.body;
        let blank = body_html_text(&current)
            .is_none_or(|html| split_event_body(&html) == (String::new(), None));
        if blank {
            match self.fetch_teams_event(event_id).await {
                Ok(teams) if teams.is_success() => {
                    for field in ["bodyContent", "bodyContentType"] {
                        if let Some(value) = teams.body.get(field) {
                            current[field] = value.clone();
                        }
                    }
                }
                // Without Teams' answer an empty body may just be one Graph left out.
                _ => current["body"] = Value::Null,
            }
        }
        Ok((graph_id, current))
    }

    /// `event_id` is the id from [`Calendar::event_for_update`].
    pub async fn update_event(&self, event_id: &str, patch: Value) -> Result<()> {
        if patch.as_object().is_some_and(|fields| fields.is_empty()) {
            return Ok(());
        }
        let url = event_item_url(event_id);
        let answer = self
            .transport
            .send(
                Request::with_body(Method::Patch, &url, patch),
                Scope::graph(CALENDARS_SCOPE),
            )
            .await?;
        if answer.is_success() {
            return Ok(());
        }
        Err(api_error(answer, &url))
    }

    async fn send_end(
        &self,
        event_id: &str,
        cancel_note: Option<&str>,
    ) -> Result<session::ApiResponse> {
        let url = event_item_url(event_id);
        let request = match cancel_note {
            Some(note) => Request::with_body(
                Method::Post,
                format!("{url}/cancel"),
                json!({"comment": note}),
            ),
            None => Request::delete(url),
        };
        self.transport
            .send(request, Scope::graph(CALENDARS_SCOPE))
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

    use chrono::{TimeZone, Weekday};

    use super::*;
    use crate::calendar::{Calendar, MonthDay};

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
    fn details_from_both_services_keep_the_label_only_teams_knows() {
        let merged = merge_detail_bodies(
            json!({"subject": "Plan"}),
            json!({"bodyContent": "Agenda", "sensitivityLabelId": "label"}),
        );
        assert_eq!(merged["subject"], "Plan");
        assert_eq!(merged["sensitivityLabelId"], "label");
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
        let summer = new_event_body(&zoned(
            Repeat::weekly_on([Weekday::Wed]),
            local(2026, 7, 15, 9, 0),
            2,
        ));
        let winter = new_event_body(&zoned(
            Repeat::weekly_on([Weekday::Wed]),
            local(2026, 12, 16, 9, 0),
            1,
        ));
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
        let body = new_event_body(&zoned(
            Repeat::weekly_on([Weekday::Wed]),
            local(2026, 10, 14, 0, 30),
            2,
        ));
        assert_eq!(body["start"]["dateTime"], "2026-10-14T00:30:00");
        assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-14");
        assert_eq!(
            body["recurrence"]["pattern"]["daysOfWeek"],
            json!(["wednesday"])
        );
    }

    #[test]
    fn without_a_zone_name_the_times_and_the_series_are_in_utc() {
        for time_zone_name in [None, Some(UNNAMED_TIME_ZONE.to_owned())] {
            let event = NewEvent {
                time_zone_name,
                start: Utc.with_ymd_and_hms(2026, 10, 13, 22, 30, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 10, 13, 23, 0, 0).unwrap(),
                local_start: local(2026, 10, 14, 0, 30),
                local_end: local(2026, 10, 14, 1, 0),
                ..event(Repeat::weekly_on([Weekday::Wed]))
            };
            let body = new_event_body(&event);
            assert_eq!(body["start"]["dateTime"], "2026-10-13T22:30:00");
            assert_eq!(body["start"]["timeZone"], "UTC");
            assert_eq!(body["recurrence"]["range"]["startDate"], "2026-10-13");
            assert_eq!(
                body["recurrence"]["pattern"]["daysOfWeek"],
                json!(["tuesday"])
            );
        }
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
            new_event_body_with_join(&elsewhere, "https://teams.microsoft.com/meet/1")["showAs"],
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
    fn a_series_move_takes_the_targets_time_on_the_masters_date() {
        let master = json!({
            "originalStartTimeZone": "W. Europe Standard Time",
            "start": {"dateTime": "2026-07-15T08:00:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-07-15T08:30:00.0000000", "timeZone": "UTC"},
        });
        let at = |day, hour| Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap();
        // An occurrence moved on its own to 15:00, dragged to 16:00, in winter time.
        let moved = series_move_body(&master, at(16, 14), at(16, 15)).unwrap();
        let zone = "W. Europe Standard Time";
        assert_eq!(
            moved,
            json!({
                "start": {"dateTime": "2026-07-15T16:00:00", "timeZone": zone},
                "end": {"dateTime": "2026-07-15T16:30:00", "timeZone": zone},
            })
        );
        assert_eq!(series_move_body(&master, at(16, 14), at(16, 23)), None);
        // 01:30 to 03:30 on the night the clocks go forward: one hour passes, the meeting takes two.
        let master = json!({
            "originalStartTimeZone": "W. Europe Standard Time",
            "start": {"dateTime": "2026-03-29T00:30:00.0000000", "timeZone": "UTC"},
            "end": {"dateTime": "2026-03-29T01:30:00.0000000", "timeZone": "UTC"},
        });
        let moved = series_move_body(&master, at(16, 1), at(16, 3)).unwrap();
        assert_eq!(moved["start"]["dateTime"], "2026-03-29T04:00:00");
        assert_eq!(moved["end"]["dateTime"], "2026-03-29T06:00:00");
    }

    #[test]
    fn recurrence_maps_to_graph_patterns() {
        let daily = new_event_body(&event(Repeat::Daily { every: 1 }));
        assert_eq!(daily["recurrence"]["pattern"]["type"], "daily");
        assert_eq!(daily["recurrence"]["pattern"]["interval"], 1);
        assert_eq!(daily["recurrence"]["range"]["type"], "noEnd");
        assert_eq!(daily["recurrence"]["range"]["startDate"], "2026-10-14");
        let weekdays = new_event_body(&event(Repeat::weekly_on([
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
        ])));
        assert_eq!(weekdays["recurrence"]["pattern"]["type"], "weekly");
        assert_eq!(
            weekdays["recurrence"]["pattern"]["daysOfWeek"],
            json!(["monday", "tuesday", "wednesday", "thursday", "friday"])
        );
        let monthly = new_event_body(&zoned(
            Repeat::Monthly {
                every: 1,
                on: MonthDay::Date,
            },
            local(2026, 10, 14, 9, 0),
            2,
        ));
        assert_eq!(
            monthly["recurrence"]["pattern"],
            json!({"type": "absoluteMonthly", "interval": 1, "dayOfMonth": 14})
        );
        let yearly = new_event_body(&zoned(
            Repeat::Yearly { on: MonthDay::Date },
            local(2026, 10, 14, 9, 0),
            2,
        ));
        assert_eq!(
            yearly["recurrence"]["pattern"],
            json!({"type": "absoluteYearly", "interval": 1, "dayOfMonth": 14, "month": 10})
        );
        let ending = NewEvent {
            day_shift: 1,
            options: EventOptions {
                repeat_until: NaiveDate::from_ymd_opt(2027, 1, 31),
                ..EventOptions::default()
            },
            ..event(Repeat::Daily { every: 1 })
        };
        let range = &new_event_body(&ending)["recurrence"]["range"];
        assert_eq!(range["type"], "endDate");
        assert_eq!(range["endDate"], "2027-02-01");
        let weekly = new_event_body(&event(Repeat::weekly_on([Weekday::Wed])));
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

    const TEAMS_BODY: &str = "<html><head><style>p{margin:0}</style></head><body><div>Agenda: roadmap<br>Bring numbers &amp; notes</div><div style=\"width:100%\"><span>________________________________________________________________________________</span></div><div class=\"me-email-text\">Microsoft Teams meeting <a href=\"https://teams.microsoft.com/meet/1\">Join</a></div></body></html>";

    #[test]
    fn the_body_splits_into_own_text_and_the_join_block() {
        let (text, tail) = split_event_body(TEAMS_BODY);
        assert_eq!(text, "Agenda: roadmap\nBring numbers & notes");
        let tail = tail.unwrap();
        assert!(tail.starts_with("<div style=\"width:100%\">"));
        assert!(tail.contains("https://teams.microsoft.com/meet/1"));
        let (plain, none) = split_event_body("<p>Just text</p><p>Second</p>");
        assert_eq!(plain, "Just text\nSecond");
        assert!(none.is_none());
    }

    #[test]
    fn an_unchanged_edit_patches_nothing() {
        let original = event(Repeat::Never);
        assert_eq!(
            event_update_body(&original, &original.clone(), &json!({})),
            Some(json!({}))
        );
    }

    #[test]
    fn an_edit_patches_only_what_changed() {
        let original = event(Repeat::Never);
        let edited = NewEvent {
            subject: "Planning, moved".into(),
            start: original.start + chrono::Duration::hours(1),
            end: original.end + chrono::Duration::hours(1),
            local_start: original.local_start + chrono::Duration::hours(1),
            local_end: original.local_end + chrono::Duration::hours(1),
            show_as: ShowAs::Tentative,
            ..original.clone()
        };
        let patch = event_update_body(&original, &edited, &json!({})).unwrap();
        assert_eq!(patch["subject"], "Planning, moved");
        assert_eq!(
            patch["start"],
            json!({"dateTime": "2026-10-14T10:30:00", "timeZone": "UTC"})
        );
        assert_eq!(patch["end"]["dateTime"], "2026-10-14T11:00:00");
        assert_eq!(patch["showAs"], "tentative");
        for untouched in ["attendees", "body", "recurrence"] {
            assert!(patch.get(untouched).is_none(), "{untouched} was sent");
        }
    }

    #[test]
    fn a_meeting_that_starts_to_repeat_gets_its_times_in_the_mailbox_zone() {
        let original = zoned(Repeat::Never, local(2026, 10, 14, 11, 30), 2);
        let weekdays = NewEvent {
            repeat: Repeat::weekly_on([
                Weekday::Mon,
                Weekday::Tue,
                Weekday::Wed,
                Weekday::Thu,
                Weekday::Fri,
            ]),
            day_shift: 1,
            ..original.clone()
        };
        let patch = event_update_body(&original, &weekdays, &json!({})).unwrap();
        assert_eq!(
            patch["start"],
            json!({"dateTime": "2026-10-14T11:30:00", "timeZone": "W. Europe Standard Time"})
        );
        assert_eq!(patch["end"]["timeZone"], "W. Europe Standard Time");
        assert_eq!(patch["recurrence"]["pattern"]["daysOfWeek"][0], "tuesday");
        let once = event_update_body(&weekdays, &original, &json!({})).unwrap();
        assert_eq!(once, json!({"recurrence": null}));
    }

    #[test]
    fn edited_details_keep_the_join_block_and_new_people_replace_the_list() {
        let original = with_teams_body();
        let edited = NewEvent {
            details: "New agenda <draft>".into(),
            attendees: vec![Attendee {
                name: "Jonas Ortega".into(),
                address: "jonas@example.invalid".into(),
            }],
            repeat: Repeat::weekly_on([Weekday::Wed]),
            ..original.clone()
        };
        let server = json!({
            "body": {"contentType": "html", "content": TEAMS_BODY},
            "attendees": [
                {"type": "optional", "emailAddress": {"name": "Mara Lindqvist", "address": "MARA@example.invalid"}},
                {"type": "resource", "emailAddress": {"name": "Room 4", "address": "room4@example.invalid"}},
            ],
        });
        let patch = event_update_body(&original, &edited, &server).unwrap();
        let content = patch["body"]["content"].as_str().unwrap();
        assert!(content.starts_with("<div>New agenda &lt;draft&gt;</div>"));
        assert!(content.contains("https://teams.microsoft.com/meet/1"));
        assert_eq!(patch["body"]["contentType"], "html");
        assert_eq!(
            patch["attendees"],
            json!([
                {"type": "resource", "emailAddress": {"name": "Room 4", "address": "room4@example.invalid"}},
                {"type": "required", "emailAddress": {"name": "Jonas Ortega", "address": "jonas@example.invalid"}},
            ])
        );
        assert_eq!(patch["recurrence"]["pattern"]["type"], "weekly");
        let once = NewEvent {
            repeat: Repeat::Never,
            ..edited.clone()
        };
        let back = event_update_body(&edited, &once, &server).unwrap();
        assert_eq!(back, json!({"recurrence": null}));
    }

    fn with_teams_body() -> NewEvent {
        NewEvent {
            details: split_event_body(TEAMS_BODY).0,
            ..event(Repeat::Never)
        }
    }

    fn with_people(original: &NewEvent, addresses: &[&str]) -> NewEvent {
        NewEvent {
            attendees: addresses
                .iter()
                .map(|address| Attendee {
                    name: (*address).into(),
                    address: (*address).into(),
                })
                .collect(),
            ..original.clone()
        }
    }

    #[test]
    fn someone_removed_elsewhere_is_not_invited_again() {
        let original = with_people(
            &event(Repeat::Never),
            &["mara@example.invalid", "gone@example.invalid"],
        );
        let edited = with_people(
            &original,
            &[
                "mara@example.invalid",
                "gone@example.invalid",
                "new@example.invalid",
            ],
        );
        let server = json!({"attendees": [
            {"type": "optional", "emailAddress": {"address": "mara@example.invalid"}},
        ]});
        let patch = event_update_body(&original, &edited, &server).unwrap();
        let sent: Vec<_> = patch["attendees"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(graph_attendee_address)
            .collect();
        assert_eq!(sent, ["mara@example.invalid", "new@example.invalid"]);
        assert_eq!(patch["attendees"][0]["type"], "optional");
    }

    #[test]
    fn people_are_not_replaced_without_the_servers_list() {
        let original = event(Repeat::Never);
        let edited = with_people(&original, &["new@example.invalid"]);
        for server in [json!({}), json!({"attendees": []})] {
            assert_eq!(event_update_body(&original, &edited, &server), None);
        }
        let alone = with_people(&original, &[]);
        assert!(event_update_body(&alone, &edited, &json!({"attendees": []})).is_some());
    }

    #[test]
    fn details_keep_the_join_block_of_a_teams_body() {
        let original = with_teams_body();
        let edited = NewEvent {
            details: "New".into(),
            ..original.clone()
        };
        let server = json!({
            "isOnlineMeeting": true,
            "body": {"contentType": "html", "content": ""},
            "bodyContent": TEAMS_BODY,
        });
        let patch = event_update_body(&original, &edited, &server).unwrap();
        let content = patch["body"]["content"].as_str().unwrap();
        assert!(content.starts_with("<div>New</div>"));
        assert!(content.contains("https://teams.microsoft.com/meet/1"));
    }

    #[test]
    fn details_are_not_replaced_when_the_body_is_missing_or_changed_elsewhere() {
        let blank = event(Repeat::Never);
        let edited = NewEvent {
            details: "New".into(),
            ..blank.clone()
        };
        let unread = json!({"isOnlineMeeting": true, "body": {"content": ""}});
        assert_eq!(event_update_body(&blank, &edited, &unread), None);
        let offline = json!({"isOnlineMeeting": false, "body": {"content": ""}});
        assert!(event_update_body(&blank, &edited, &offline).is_some());
        for missing in [json!({}), json!({"body": null})] {
            assert_eq!(event_update_body(&blank, &edited, &missing), None);
        }
        let changed = json!({"body": {"contentType": "html", "content": "<p>Other text</p>"}});
        assert_eq!(
            event_update_body(&with_teams_body(), &edited, &changed),
            None
        );
    }

    #[test]
    fn a_line_of_underscores_in_the_own_text_is_not_the_join_block() {
        let own = "<div>Agenda<br>____________________<br>Bring notes</div>";
        let text = "Agenda\n____________________\nBring notes";
        assert_eq!(split_event_body(own), (text.to_owned(), None));
        let block = "<div>____________________</div><div><a href=\"https://teams.microsoft.com/meet/1\">Join</a></div><div>____________________</div>";
        let (before, tail) = split_event_body(&format!("{own}{block}"));
        assert_eq!(before, text);
        assert_eq!(tail.as_deref(), Some(block));
        let (shared, tail) = split_event_body(
            "<div>Agenda<br>____________________<br>Join: https://teams.microsoft.com/meet/1</div>",
        );
        assert_eq!(shared, "Agenda");
        assert!(tail.unwrap().starts_with("____________________<br>"));
        let bare = format!("{own}<div>https://teams.microsoft.com/meet/1</div>");
        let (before, tail) = split_event_body(&bare);
        assert_eq!(before, text);
        assert!(tail.unwrap().contains("https://teams.microsoft.com/meet/1"));
    }

    #[test]
    fn teams_links_after_the_join_block_do_not_move_its_start() {
        let block = "<div>____________________</div><div><a href=\"https://teams.microsoft.com/meet/1\">Join</a></div><div>____________________</div>";
        for signature in [
            "<a href=\"https://teams.microsoft.com/l/chat/0/0?users=me\">Chat</a>",
            "<a href=\"https://teams.microsoft.com/meet/2\">My room</a>",
            "https://teams.microsoft.com/meet/2",
        ] {
            let tail = format!("{block}<div>{signature}</div>");
            assert_eq!(
                split_event_body(&format!("<div>Agenda</div>{tail}")),
                ("Agenda".to_owned(), Some(tail))
            );
        }
    }

    #[test]
    fn a_join_block_that_ends_with_a_bare_link_stays_whole() {
        let link = "https://teams.microsoft.com/meet/1";
        for block in [
            format!(
                "<div>________________</div><div><a href=\"tel:+12025550123\">Dial in</a></div><div>{link}</div>"
            ),
            format!(
                "<div>________________</div><div><a href=\"{link}\">Join</a><br>Meeting ID: 1</div><div>{link}</div>"
            ),
        ] {
            assert_eq!(
                split_event_body(&format!("<div>Agenda</div>{block}")),
                ("Agenda".to_owned(), Some(block))
            );
        }
        let linked =
            format!("<div>Agenda<br>________________<br>Notes</div><a href=\"{link}\">{link}</a>");
        assert_eq!(
            split_event_body(&linked).0,
            "Agenda\n________________\nNotes"
        );
    }

    /// What Graph returns for a meeting created without details, with other ids.
    const BLOCK_ONLY_BODY: &str = "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\n<!-- converted from text -->\n<style><!-- .EmailQuote { margin-left: 1pt; } --></style></head>\n<body>\n<font size=\"2\"><span style=\"font-size:11pt;\"><div class=\"PlainText\">Microsoft Teams meeting<br>\nJoin: <a href=\"https://teams.microsoft.com/meet/1?p=x\">https://teams.microsoft.com/meet/1?p=x</a><br>\nMeeting ID: 1<br>\nPasscode: x<br>\nNeed help? <a href=\"https://aka.ms/JoinTeamsMeeting?omkt=en-US\">https://aka.ms/JoinTeamsMeeting?omkt=en-US</a><br>\nSystem reference: <a href=\"https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0\">https://teams.microsoft.com/l/meetup-join/19%3ameeting_x%40thread.v2/0</a><br>\n________________________________<br>\n<br>\n________________________________<br>\nFor organizers<br>\nMeeting options: <a href=\"https://teams.microsoft.com/meetingOptions/?language=en-US\">https://teams.microsoft.com/meetingOptions/?language=en-US</a><br>\n</div></span></font>\n</body>\n</html>\n";

    #[test]
    fn details_can_be_added_to_a_meeting_created_without_any() {
        let original = event(Repeat::Never);
        let original = NewEvent {
            details: split_event_body(BLOCK_ONLY_BODY).0,
            ..original
        };
        assert_eq!(original.details, "");
        let edit = |original: &NewEvent, details: &str, html: &str| {
            let edited = NewEvent {
                details: details.into(),
                ..original.clone()
            };
            let server = json!({
                "isOnlineMeeting": true,
                "body": {"contentType": "html", "content": html},
            });
            let patch = event_update_body(original, &edited, &server).unwrap();
            (
                edited,
                patch["body"]["content"].as_str().unwrap().to_owned(),
            )
        };
        let (first, html) = edit(&original, "Agenda\nNotes", BLOCK_ONLY_BODY);
        assert!(html.starts_with("<div>Agenda<br>Notes</div><div>____"));
        for kept in [
            "Passcode: x",
            "/meet/1?p=x",
            "meetup-join",
            "meetingOptions",
        ] {
            assert!(html.contains(kept), "{kept}");
        }
        assert_eq!(split_event_body(&html).0, "Agenda\nNotes");
        let (_, html) = edit(&first, "", &html);
        assert_eq!(split_event_body(&html).0, "");
        assert_eq!(html.matches("Passcode: x").count(), 1);
        let unclear =
            BLOCK_ONLY_BODY.replace("Microsoft Teams meeting", "Own<br>Microsoft Teams meeting");
        assert_eq!(split_event_body(&unclear).1, None);
    }

    #[test]
    fn a_copy_keeps_the_agenda_and_nothing_of_the_old_meeting() {
        let link = "https://teams.microsoft.com/meet/1?p=x";
        let block = format!(
            "<div>{LONG_LINE}</div><a href=\"{link}\">Join</a><br>Passcode: x<div>{LONG_LINE}</div>"
        );
        let filtered_block = block.replace("teams.microsoft.com", "filter.example");
        let parts = "<div>Agenda<br>________________<br>Notes</div>";
        let parts_text = "Agenda\n________________\nNotes";
        for (html, copied) in [
            (BLOCK_ONLY_BODY.to_owned(), ""),
            (block.clone(), ""),
            (format!("<p>Agenda</p>{block}"), "Agenda"),
            (format!("{parts}{block}"), parts_text),
            (format!("{parts}{filtered_block}"), parts_text),
            (format!("{parts}{link}"), parts_text),
            (parts.to_owned(), parts_text),
            (
                "<p>Agenda</p>Join: https://teams.example/meetup-join/1".to_owned(),
                "Agenda",
            ),
        ] {
            assert_eq!(reusable_event_text(&html), copied, "{html}");
        }
    }

    #[test]
    fn a_copy_keeps_the_link_of_another_meeting_in_the_agenda() {
        let agenda = "<p>First https://teams.microsoft.com/meet/2</p><p>Then us</p>";
        let block = format!(
            "<div>{LONG_LINE}</div><a href=\"https://teams.microsoft.com/meet/1\">Join</a>\
             <a href=\"https://teams.microsoft.com/meetingOptions/?x=1\">Options</a>"
        );
        for html in [agenda.to_owned(), format!("{agenda}{block}")] {
            assert_eq!(
                reusable_event_text(&html),
                "First https://teams.microsoft.com/meet/2\nThen us"
            );
        }
    }

    #[test]
    fn blocks_rows_and_headings_are_lines_and_hidden_parts_are_not_text() {
        for (html, text) in [
            (
                "<head><title>Old</title></head><style>p { color: red }</style><header>Top</header><!-- <p>note</p> --><p>End</p>",
                "Top\nEnd",
            ),
            (
                "<h1>Agenda &amp; goals</h1>One<h4>Two</h4>Three",
                "Agenda & goals\nOne\nTwo\nThree",
            ),
            (
                "<table><tr><th>What</th><th>When</th></tr><tr><td>First</td><td>9:00</td></tr></table>",
                "What When\nFirst 9:00",
            ),
            (
                "<tr><td><p>First</p></td><td><p>9:00</p></td></tr>",
                "First\n9:00",
            ),
            ("<ul><li>First<ul><li>Sub</li></ul></li></ul>", "First\nSub"),
            ("Agenda<div>Notes</div>", "Agenda\nNotes"),
            ("<div><p>One</p><p><br></p><p>Two</p></div>", "One\n\nTwo"),
        ] {
            assert_eq!(split_event_body(html), (text.to_owned(), None));
        }
    }

    #[test]
    fn line_breaks_in_the_html_source_are_not_lines_of_text() {
        let (text, _) =
            split_event_body("<p>One\r\ntwo</p>\n<div>Three<br>\nFour<br>\n<br>\nFive</div>");
        assert_eq!(text, "One two\nThree\nFour\n\nFive");
    }

    #[test]
    fn no_order_of_body_parts_loses_a_join_link() {
        let parts = [
            "",
            "<div>Agenda ž</div>",
            "<div>________________</div>",
            "<br>________________<br>",
            "<a href=\"https://teams.microsoft.com/meet/1\">Join</a>",
            "<div>https://teams.microsoft.com/meet/1</div>",
            "<a href=\"https://Teams.Live.com/meet/2\">https://teams.live.com/meet/2</a>",
            "<p>See https://teams.microsoft.com/meet/3 ________________</p>",
            "<a href=\"tel:1\">Dial in</a>",
            "<a href=\"https://aka.ms/JoinTeamsMeeting\">Help</a>",
        ];
        let count = parts.len();
        for order in 0..count.pow(4) {
            let html: String = (0..4)
                .map(|place| parts[order / count.pow(place) % count])
                .collect();
            let original = NewEvent {
                details: split_event_body(&html).0,
                ..event(Repeat::Never)
            };
            let edited = NewEvent {
                details: "New".into(),
                ..original.clone()
            };
            let server = json!({"body": {"contentType": "html", "content": html}});
            if let Some(patch) = event_update_body(&original, &edited, &server) {
                let content = patch["body"]["content"].as_str().unwrap();
                for (_, link) in join_links(&html) {
                    assert!(content.contains(link), "{html} lost {link}");
                }
            }
        }
    }

    #[test]
    fn details_are_not_replaced_when_a_join_link_would_be_lost() {
        let link = "https://teams.microsoft.com/meet/1";
        let block = format!("<div>________________</div><a href=\"{link}\">Join</a>");
        let replaced = |online: bool, html: &str| {
            let original = NewEvent {
                details: split_event_body(html).0,
                ..event(Repeat::Never)
            };
            let edited = NewEvent {
                details: "New".into(),
                ..original.clone()
            };
            let server = json!({
                "isOnlineMeeting": online,
                "body": {"contentType": "html", "content": html},
            });
            event_update_body(&original, &edited, &server).is_some()
        };
        for online in [true, false] {
            assert!(replaced(online, &format!("<p>Agenda</p>{block}")));
            for lost in [
                format!("<p>Agenda</p><a href=\"{link}\">Join here</a>"),
                format!("<p>Join at {link} please</p>"),
                format!(
                    "<p>See https://teams.microsoft.com/other</p><a href=\"{link}\">Join here</a>"
                ),
                format!("<a href=\"https://Teams.Microsoft.com/meet/2\">Other</a>{block}"),
                format!("<p>See https://teams.microsoft.com/meet/2</p>{block}"),
                format!("<p>See {link}</p>{}", block.replace("/meet/1", "/meet/12")),
            ] {
                assert!(!replaced(online, &lost), "{lost}");
            }
        }
        let no_join_link =
            "<p>Agenda</p><a href=\"https://teams.microsoft.com/l/chat/0/0\">Chat</a>";
        assert!(replaced(false, no_join_link));
        assert!(!replaced(true, no_join_link));
    }

    #[test]
    fn a_bare_join_link_stays_out_of_the_text_and_in_the_invitation() {
        let url = "https://teams.microsoft.com/l/meetup-join/x?a=1&b=2";
        let created = new_event_body_with_join(
            &NewEvent {
                details: "Agenda".into(),
                ..event(Repeat::Never)
            },
            url,
        );
        let html = body_html_text(&created).unwrap();
        let (text, tail) = split_event_body(&html);
        assert_eq!(text, "Agenda");
        let edited = text_to_html("New agenda") + &tail.unwrap();
        assert!(edited.contains("x?a=1&amp;b=2"));
        let again = split_event_body(&edited);
        assert_eq!(again.0, "New agenda");
        assert!(again.1.is_some());
        assert_eq!(split_event_body(url).0, "");
        let mentioned = format!("<p>See {url}</p>");
        assert_eq!(split_event_body(&mentioned).1, None);
    }

    #[test]
    fn an_edit_moves_roles_adds_rooms_and_keeps_booked_ones() {
        let person = |name: &str| Attendee {
            name: name.into(),
            address: format!("{name}@example.com"),
        };
        let original = NewEvent {
            attendees: vec![person("ann"), person("ben")],
            optional_attendees: vec![person("cleo")],
            location: Some("Room A".into()),
            ..event(Repeat::Never)
        };
        let server = |name: &str, role: &str| json!({"type": role, "emailAddress": {"name": name, "address": format!("{name}@example.com")}});
        let current = json!({"attendees": [
            server("ann", "required"), server("ben", "required"),
            server("cleo", "optional"), server("room-a", "resource"),
        ]});
        let edited = NewEvent {
            attendees: vec![person("ann"), person("cleo")],
            optional_attendees: vec![person("dan")],
            rooms: vec![person("room-b")],
            options: EventOptions {
                reminder: Some(EventReminder::Off),
                categories: vec!["Blue".into()],
                ..original.options.clone()
            },
            ..original.clone()
        };
        let patch = event_update_body(&original, &edited, &current).unwrap();
        let roles: Vec<(&str, &str)> = patch["attendees"]
            .as_array()
            .unwrap()
            .iter()
            .map(|attendee| {
                let name = attendee["emailAddress"]["name"].as_str().unwrap();
                (name, attendee["type"].as_str().unwrap())
            })
            .collect();
        assert_eq!(
            roles,
            [
                ("ann", "required"),
                ("cleo", "required"),
                ("room-a", "resource"),
                ("dan", "optional"),
                ("room-b", "resource"),
            ]
        );
        assert_eq!(patch["locations"].as_array().unwrap().len(), 2);
        assert!(patch.get("location").is_none());
        assert_eq!(patch["isReminderOn"], false);
        assert_eq!(patch["categories"], json!(["Blue"]));
        assert_eq!(
            event_update_body(&original, &original, &current),
            Some(json!({}))
        );
        let cleared = NewEvent {
            location: None,
            ..original.clone()
        };
        assert_eq!(
            event_update_body(&original, &cleared, &current),
            Some(json!({"location": {"displayName": ""}}))
        );
    }

    #[tokio::test]
    async fn update_event_sends_a_graph_patch_and_skips_an_empty_one() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(200, json!({}))]), "emea");
        calendar.update_event("AAMk=", json!({})).await.unwrap();
        assert!(calendar.transport.sent.lock().unwrap().is_empty());
        calendar
            .update_event("AAMk=", json!({"subject": "New"}))
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0, Method::Patch);
        assert_eq!(
            sent[0].1,
            "https://graph.microsoft.com/v1.0/me/events/AAMk%3D"
        );
        assert_eq!(sent[0].2, Some(json!({"subject": "New"})));
    }

    #[tokio::test]
    async fn an_unknown_id_is_looked_up_and_read_from_graph_before_an_edit() {
        let found = json!({"id": "graph-id", "body": {"content": "<p>Agenda</p>"}});
        let calendar = Calendar::with_transport(
            Scripted::new(vec![
                (404, json!({"error": {"message": "not found"}})),
                (200, json!({"value": [{"id": "graph-id"}]})),
                (200, found.clone()),
            ]),
            "emea",
        );
        let read = calendar
            .event_for_update("mt-id", Some("uid-1"))
            .await
            .unwrap();
        assert_eq!(read, ("graph-id".to_owned(), found));
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 3);
        assert!(sent[2].1.contains("graph.microsoft.com"));
        assert!(sent[2].1.contains("/graph-id?"));
    }

    #[tokio::test]
    async fn an_edit_takes_only_a_missing_body_from_teams() {
        let graph = json!({"id": "AAMk=", "body": {"content": "<html><body></body></html>"}, "attendees": []});
        let calendar = Calendar::with_transport(
            Scripted::new(vec![
                (200, graph),
                (
                    200,
                    json!({"bodyContent": TEAMS_BODY, "attendees": [{"address": "mara@example.invalid"}]}),
                ),
            ]),
            "emea",
        );
        let (_, current) = calendar.event_for_update("AAMk=", None).await.unwrap();
        assert_eq!(current["bodyContent"], TEAMS_BODY);
        assert_eq!(current["attendees"], json!([]));
    }

    #[tokio::test]
    async fn an_empty_body_counts_as_read_only_with_teams_answer() {
        let graph = json!({"id": "AAMk=", "body": {"contentType": "html", "content": ""}});
        for (status, read) in [(200, true), (503, false)] {
            let calendar = Calendar::with_transport(
                Scripted::new(vec![(200, graph.clone()), (status, json!({}))]),
                "emea",
            );
            let (_, current) = calendar.event_for_update("AAMk=", None).await.unwrap();
            assert_eq!(has_body(&current), read);
        }
    }

    #[tokio::test]
    async fn an_edit_does_not_start_from_teams_when_graph_fails() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(503, json!({}))]), "emea");
        assert!(calendar.event_for_update("AAMk=", None).await.is_err());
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
    async fn cancel_event_sends_the_note() {
        let calendar = Calendar::with_transport(Scripted::new(vec![(202, Value::Null)]), "emea");
        calendar.cancel_event("AAMk=", None, "Sorry").await.unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert_eq!(sent[0].0, Method::Post);
        assert_eq!(
            sent[0].1,
            "https://graph.microsoft.com/v1.0/me/events/AAMk%3D/cancel"
        );
        assert_eq!(sent[0].2, Some(json!({"comment": "Sorry"})));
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
