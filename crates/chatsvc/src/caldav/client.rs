use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Client, Method, StatusCode, header};
use uuid::Uuid;

use crate::calendar::{
    AttendeeResponseCounts, CalendarEvent, CalendarSource, EventAttendee, ResponseType, ShowAs,
};
use crate::error::{Error, Result};
use crate::ical::{
    AnswerFor, CalDavEventDraft, ExpansionBudget, exclude_occurrence_from_ics, expand_events,
    holds_series, is_own_attendee, parse_calendar, set_partstat,
};

use super::discovery::{DiscoverResult, discover, reject_https_downgrade, resolve_url};
use super::xml::{calendar_query_body, parse_calendar_query, parse_multistatus, propfind_body};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone)]
pub struct ListedCalendar {
    pub href: String,
    pub summary: String,
    pub color: Option<String>,
    pub writable: bool,
}

#[derive(Debug, Clone)]
pub struct CalDavEvent {
    pub event: CalendarEvent,
    pub href: String,
    pub etag: Option<String>,
}

pub struct CalDavClient {
    http: Client,
    username: String,
    password: String,
}

impl CalDavClient {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Result<Self> {
        session::ensure_crypto_provider();
        let http = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let previous = attempt.previous().last().map(|u| u.as_str()).unwrap_or("");
                let next = attempt.url().as_str();
                if previous.starts_with("https://") && next.starts_with("http://") {
                    attempt.error(std::io::Error::other("https downgrade"))
                } else if attempt.previous().len() > 10 {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .map_err(map_reqwest)?;
        Ok(CalDavClient {
            http,
            username: username.into(),
            password: password.into(),
        })
    }

    pub async fn discover(&self, url: &str) -> Result<DiscoverResult> {
        discover(self, url).await
    }

    pub async fn list_calendars(&self, home_set: &str) -> Result<Vec<ListedCalendar>> {
        let body = propfind_body(&[
            "<d:displayname/>",
            "<d:resourcetype/>",
            "<d:current-user-privilege-set/>",
            "<c:supported-calendar-component-set/>",
            "<x:calendar-color/>",
        ]);
        let xml = self.propfind(home_set, "1", &body).await?;
        let mut calendars = Vec::new();
        for response in parse_multistatus(&xml) {
            if !response.resource_type_calendar {
                continue;
            }
            // Prefer VEVENT; if component set absent, still include calendar collections.
            if !response.supports_vevent
                && xml.contains("supported-calendar-component-set")
                && response.href.contains("todo")
            {
                continue;
            }
            let href = resolve_url(home_set, &response.href)?;
            calendars.push(ListedCalendar {
                href,
                summary: response
                    .displayname
                    .unwrap_or_else(|| "Calendar".to_owned()),
                color: response.calendar_color,
                writable: response.writable,
            });
        }
        Ok(calendars)
    }

    pub async fn fetch_events(
        &self,
        calendar_href: &str,
        account_id: &str,
        calendar_name: Option<&str>,
        own_addresses: &[String],
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<CalDavEvent>> {
        let start = from.format("%Y%m%dT%H%M%SZ").to_string();
        let end = to.format("%Y%m%dT%H%M%SZ").to_string();
        let mut resources = self.calendar_query(calendar_href, &start, &end, true).await;
        if resources.is_err() {
            resources = self
                .calendar_query(calendar_href, &start, &end, false)
                .await;
        }
        let resources = resources?;
        let mut out = Vec::new();
        let mut budget = ExpansionBudget::default();
        for (href, etag, data) in resources {
            let Ok(absolute) = resolve_url(calendar_href, &href) else {
                log::warn!("CalDAV skipped an event stored on another site");
                continue;
            };
            let parsed = parse_calendar(&data);
            let series_uids: HashSet<String> = parsed
                .iter()
                .filter(|event| {
                    event.rrule.is_some()
                        || !event.rdates.is_empty()
                        || event.recurrence_id.is_some()
                })
                .map(|event| event.uid.clone())
                .collect();
            let expanded = expand_events(parsed, from, to, &mut budget);
            for item in expanded {
                let mut event =
                    to_calendar_event(&item, account_id, &absolute, calendar_name, own_addresses);
                let uid = event.ical_uid.clone().unwrap_or_default();
                let series = series_uids.contains(&uid) || item.recurrence_id.is_some();
                event.series = series;
                // A moved occurrence is known by its original start (RFC 5545 3.8.4.4).
                let slot = item.recurrence_id.map_or(item.start, |id| id.instant());
                event.object_id = object_id_for(&absolute, &uid, series, slot);
                out.push(CalDavEvent {
                    event,
                    href: absolute.clone(),
                    etag: etag.clone(),
                });
            }
        }
        Ok(out)
    }

    pub async fn put_event(
        &self,
        calendar_href: &str,
        draft: &CalDavEventDraft,
        stamp: DateTime<Utc>,
    ) -> Result<String> {
        let href = format!("{}{}.ics", ensure_trailing_slash(calendar_href), draft.uid);
        let body = crate::ical::build_vevent(draft, stamp);
        let response = self
            .http
            .put(&href)
            .basic_auth(&self.username, Some(&self.password))
            .header(header::CONTENT_TYPE, "text/calendar; charset=utf-8")
            .header(header::IF_NONE_MATCH, "*")
            .body(body)
            .send()
            .await
            .map_err(map_reqwest)?;
        ensure_auth(response.status())?;
        if !response.status().is_success() {
            return Err(Error::UnexpectedAnswer(format!(
                "CalDAV PUT failed: {}",
                response.status()
            )));
        }
        Ok(href)
    }

    /// Deletes an event that does not repeat. A file that holds a series by now stays: all of its
    /// meetings would go.
    pub async fn delete(&self, href: &str, etag: Option<&str>) -> Result<()> {
        let response = self
            .http
            .get(href)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .map_err(map_reqwest)?;
        ensure_auth(response.status())?;
        if is_gone(response.status()) {
            return Ok(());
        }
        if !response.status().is_success() {
            return Err(Error::UnexpectedAnswer(format!(
                "CalDAV GET failed: {}",
                response.status()
            )));
        }
        // A weak tag never matches there (RFC 9110 13.1.1).
        let fresh_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.starts_with("W/"))
            .map(|v| v.trim_matches('"').to_owned());
        if holds_series(&response.text().await.map_err(map_reqwest)?) {
            return Err(changed_on_server());
        }
        let mut request = self
            .http
            .delete(href)
            .basic_auth(&self.username, Some(&self.password));
        if let Some(etag) = etag.or(fresh_etag.as_deref()) {
            request = request.header(header::IF_MATCH, format!("\"{etag}\""));
        }
        let response = request.send().await.map_err(map_reqwest)?;
        if response.status() == StatusCode::PRECONDITION_FAILED {
            return Err(changed_on_server());
        }
        ensure_auth(response.status())?;
        if is_gone(response.status()) || response.status().is_success() {
            return Ok(());
        }
        Err(Error::UnexpectedAnswer(format!(
            "CalDAV DELETE failed: {}",
            response.status()
        )))
    }

    /// Exclude one occurrence by EXDATE on the master; does not DELETE the series href.
    pub async fn exclude_occurrence(
        &self,
        href: &str,
        occurrence: DateTime<Utc>,
        etag: Option<&str>,
    ) -> Result<()> {
        let response = self
            .http
            .get(href)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .map_err(map_reqwest)?;
        ensure_auth(response.status())?;
        let fresh_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim_matches('"').to_owned());
        let body = response.text().await.map_err(map_reqwest)?;
        let updated = exclude_occurrence_from_ics(&body, occurrence)?;
        let match_etag = etag.or(fresh_etag.as_deref());
        let mut request = self
            .http
            .put(href)
            .basic_auth(&self.username, Some(&self.password))
            .header(header::CONTENT_TYPE, "text/calendar; charset=utf-8")
            .body(updated);
        if let Some(etag) = match_etag {
            request = request.header(header::IF_MATCH, format!("\"{etag}\""));
        }
        let response = request.send().await.map_err(map_reqwest)?;
        if response.status() == StatusCode::PRECONDITION_FAILED {
            return Err(changed_on_server());
        }
        ensure_auth(response.status())?;
        if !response.status().is_success() {
            return Err(Error::UnexpectedAnswer(format!(
                "CalDAV EXDATE failed: {}",
                response.status()
            )));
        }
        Ok(())
    }

    /// Saves the user's answer.
    pub async fn update_partstat(
        &self,
        href: &str,
        answer_for: AnswerFor,
        etag: Option<&str>,
        own_addresses: &[String],
        partstat: &str,
    ) -> Result<()> {
        let response = self
            .http
            .get(href)
            .basic_auth(&self.username, Some(&self.password))
            .send()
            .await
            .map_err(map_reqwest)?;
        ensure_auth(response.status())?;
        let fresh_etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim_matches('"').to_owned());
        let body = response.text().await.map_err(map_reqwest)?;
        let updated = set_partstat(&body, answer_for, own_addresses, partstat)?;
        let match_etag = etag.or(fresh_etag.as_deref());
        let mut request = self
            .http
            .put(href)
            .basic_auth(&self.username, Some(&self.password))
            .header(header::CONTENT_TYPE, "text/calendar; charset=utf-8")
            .body(updated);
        if let Some(etag) = match_etag {
            request = request.header(header::IF_MATCH, format!("\"{etag}\""));
        }
        let response = request.send().await.map_err(map_reqwest)?;
        if response.status() == StatusCode::PRECONDITION_FAILED {
            return Err(changed_on_server());
        }
        ensure_auth(response.status())?;
        if !response.status().is_success() {
            return Err(Error::UnexpectedAnswer(format!(
                "CalDAV RSVP failed: {}",
                response.status()
            )));
        }
        Ok(())
    }

    pub async fn propfind(&self, url: &str, depth: &str, body: &str) -> Result<String> {
        let method = Method::from_bytes(b"PROPFIND").unwrap();
        let response = self
            .http
            .request(method, url)
            .basic_auth(&self.username, Some(&self.password))
            .header("Depth", depth)
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(body.to_owned())
            .send()
            .await
            .map_err(map_reqwest)?;
        reject_https_downgrade(url, response.url().as_str())?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let www = response
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if www.to_ascii_lowercase().contains("digest") {
                return Err(Error::UnexpectedAnswer(
                    "CalDAV Digest authentication is not supported; enable Basic auth or use an app password with Basic".into(),
                ));
            }
            return Err(Error::UnexpectedAnswer("CalDAV unauthorized".into()));
        }
        if !response.status().is_success() && response.status().as_u16() != 207 {
            return Err(Error::UnexpectedAnswer(format!(
                "CalDAV PROPFIND failed: {}",
                response.status()
            )));
        }
        response.text().await.map_err(map_reqwest)
    }

    async fn calendar_query(
        &self,
        url: &str,
        start: &str,
        end: &str,
        expand: bool,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        let method = Method::from_bytes(b"REPORT").unwrap();
        let body = calendar_query_body(start, end, expand);
        let response = self
            .http
            .request(method, url)
            .basic_auth(&self.username, Some(&self.password))
            .header("Depth", "1")
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(body)
            .send()
            .await
            .map_err(map_reqwest)?;
        ensure_auth(response.status())?;
        if !response.status().is_success() && response.status().as_u16() != 207 {
            return Err(Error::UnexpectedAnswer(format!(
                "CalDAV REPORT failed: {}",
                response.status()
            )));
        }
        let text = response.text().await.map_err(map_reqwest)?;
        Ok(parse_calendar_query(&text))
    }
}

fn to_calendar_event(
    parsed: &crate::ical::ParsedEvent,
    account_id: &str,
    calendar_id: &str,
    calendar_name: Option<&str>,
    own_addresses: &[String],
) -> CalendarEvent {
    let response = own_response(parsed, own_addresses);
    CalendarEvent {
        object_id: parsed.uid.clone(),
        subject: parsed.summary.clone(),
        start: parsed.start,
        end: parsed.end,
        all_day: parsed.all_day,
        cancelled: parsed.cancelled,
        online: parsed.join_url.is_some(),
        join_url: parsed.join_url.clone(),
        thread_id: None,
        organizer_name: parsed.organizer.as_ref().map(|(n, _)| n.clone()),
        organizer_address: parsed.organizer.as_ref().and_then(|(_, a)| a.clone()),
        ical_uid: Some(parsed.uid.clone()),
        event_type: None,
        is_series_master: false,
        last_modified: None,
        time_zone: None,
        sensitivity: parsed.private.then(|| "private".to_owned()),
        sensitivity_label: None,
        response,
        show_as: if parsed.transparent {
            ShowAs::Free
        } else {
            ShowAs::Busy
        },
        dial_in: None,
        source: CalendarSource::CalDav,
        account_id: Some(account_id.to_owned()),
        calendar_id: Some(calendar_id.to_owned()),
        sources: vec![CalendarSource::CalDav],
        location: parsed.location.clone(),
        body_preview: parsed.description.clone().map(|d| {
            if d.chars().count() > 280 {
                d.chars().take(280).collect()
            } else {
                d
            }
        }),
        body_html: parsed.description.clone(),
        // Overridden by fetch_events after expansion (RRULE is cleared on occurrences).
        series: parsed.rrule.is_some()
            || !parsed.rdates.is_empty()
            || parsed.recurrence_id.is_some(),
        series_master_id: None,
        response_counts: None::<AttendeeResponseCounts>,
        attendees: parsed
            .attendees
            .iter()
            .map(|a| EventAttendee {
                name: a.cn.clone().unwrap_or_else(|| a.mailto.clone()),
                address: Some(a.mailto.clone()),
                response: partstat_to_response(a.partstat.as_deref().unwrap_or("NEEDS-ACTION")),
                required: a
                    .role
                    .as_deref()
                    .map(|r| !r.eq_ignore_ascii_case("OPT-PARTICIPANT"))
                    .unwrap_or(true),
            })
            .collect(),
        reminders: parsed.reminders_minutes.clone(),
        source_link: None,
        web_link: None,
        calendar_name: calendar_name.map(str::to_owned),
        categories: Vec::new(),
        reminder: None,
        allow_time_proposals: None,
        appointment: None,
    }
}

fn is_gone(status: StatusCode) -> bool {
    matches!(status, StatusCode::NOT_FOUND | StatusCode::GONE)
}

fn changed_on_server() -> Error {
    Error::UnexpectedAnswer("CalDAV event changed on the server; reload and try again".into())
}

fn own_response(parsed: &crate::ical::ParsedEvent, own_addresses: &[String]) -> ResponseType {
    parsed
        .attendees
        .iter()
        .find(|attendee| is_own_attendee(attendee, own_addresses))
        .and_then(|own| own.partstat.as_deref())
        .map_or(ResponseType::NotResponded, partstat_to_response)
}

fn partstat_to_response(partstat: &str) -> ResponseType {
    match partstat.to_ascii_uppercase().as_str() {
        "ACCEPTED" => ResponseType::Accepted,
        "TENTATIVE" => ResponseType::Tentative,
        "DECLINED" => ResponseType::Declined,
        "DELEGATED" => ResponseType::NotResponded,
        _ => ResponseType::NotResponded,
    }
}

pub fn partstat_for_reply(reply: crate::calendar::Reply) -> &'static str {
    match reply {
        crate::calendar::Reply::Accept => "ACCEPTED",
        crate::calendar::Reply::Tentative => "TENTATIVE",
        crate::calendar::Reply::Decline => "DECLINED",
    }
}

fn ensure_trailing_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

fn ensure_auth(status: StatusCode) -> Result<()> {
    if status == StatusCode::UNAUTHORIZED {
        return Err(Error::UnexpectedAnswer("CalDAV unauthorized".into()));
    }
    Ok(())
}

fn map_reqwest(error: reqwest::Error) -> Error {
    // The address can hold the user's name, and the reason is logged.
    Error::UnexpectedAnswer(error.without_url().to_string())
}

pub fn new_event_uid() -> String {
    format!("{}@rusty-teams", Uuid::new_v4())
}

pub fn object_id_for(href: &str, uid: &str, series: bool, start: DateTime<Utc>) -> String {
    if series {
        format!("{href}#{uid}#{}", start.format("%Y%m%dT%H%M%SZ"))
    } else {
        format!("{href}#{uid}")
    }
}

pub fn href_from_object_id(object_id: &str) -> &str {
    object_id.split('#').next().unwrap_or(object_id)
}

/// The id of the whole series an occurrence's id belongs to: [`object_id_for`] without a date.
pub fn series_from_object_id(object_id: &str) -> Option<&str> {
    occurrence_from_object_id(object_id)?;
    object_id.rsplit_once('#').map(|(series, _)| series)
}

/// The original start of the occurrence an id of [`object_id_for`] names, `None` for an event that
/// does not repeat.
pub fn occurrence_from_object_id(object_id: &str) -> Option<DateTime<Utc>> {
    let (event, slot) = object_id.rsplit_once('#')?;
    let slot = chrono::NaiveDateTime::parse_from_str(slot, "%Y%m%dT%H%M%SZ").ok()?;
    event.contains('#').then(|| slot.and_utc())
}

#[cfg(test)]
mod object_id_tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn a_private_class_is_read_as_private_sensitivity() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261111T090000Z\r\n\
                   CLASS:PRIVATE\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let parsed = &crate::ical::parse_calendar(ics)[0];
        let event = super::to_calendar_event(parsed, "acc", "cal", None, &[]);
        assert_eq!(event.sensitivity.as_deref(), Some("private"));
    }

    #[test]
    fn series_occurrences_get_distinct_ids() {
        let start_a = Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap();
        let start_b = Utc.with_ymd_and_hms(2026, 1, 12, 9, 0, 0).unwrap();
        let a = object_id_for("https://dav.example/cal/evt.ics", "series", true, start_a);
        let b = object_id_for("https://dav.example/cal/evt.ics", "series", true, start_b);
        assert_ne!(a, b);
        assert!(a.ends_with("#20260105T090000Z"));
        assert_eq!(href_from_object_id(&a), "https://dav.example/cal/evt.ics");
        assert_eq!(occurrence_from_object_id(&a), Some(start_a));
        let single = object_id_for("https://dav.example/cal/evt.ics", "one", false, start_a);
        assert_eq!(occurrence_from_object_id(&single), None);
        assert_eq!(
            series_from_object_id(&a),
            Some("https://dav.example/cal/evt.ics#series")
        );
        assert_eq!(series_from_object_id(&single), None);
    }
}

#[cfg(test)]
mod request_tests {
    use super::*;
    use chrono::TimeZone;

    /// Answers every request with `body` and returns what was asked, until `requests` came.
    fn serve(body: String, requests: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
        serve_statuses(body, vec!["200 OK"; requests])
    }

    /// Like [`serve`], with one status for each request.
    fn serve_statuses(
        body: String,
        statuses: Vec<&'static str>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/cal/", listener.local_addr().unwrap());
        let asked = std::thread::spawn(move || {
            statuses
                .into_iter()
                .map(|status| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    let mut buffer = [0; 4096];
                    loop {
                        let read = stream.read(&mut buffer).unwrap();
                        request.extend_from_slice(&buffer[..read]);
                        let text = String::from_utf8_lossy(&request).into_owned();
                        let Some((head, sent)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        let length = head.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            (name.eq_ignore_ascii_case("content-length"))
                                .then(|| value.trim().parse::<usize>().unwrap())
                        });
                        if sent.len() >= length.unwrap_or(0) {
                            write!(
                                stream,
                                "HTTP/1.1 {status}\r\nETag: \"1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                            .unwrap();
                            return text;
                        }
                    }
                })
                .collect()
        });
        (url, asked)
    }

    /// Mondays at 9:00, of which the one on the 12th was moved to 15:00.
    const SERIES: &str = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:series\r\n\
        DTSTART:20260105T090000Z\r\nDTEND:20260105T100000Z\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:mara@example.invalid\r\n\
        ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ann@example.invalid\r\nEND:VEVENT\r\n\
        BEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID:20260112T090000Z\r\n\
        DTSTART:20260112T150000Z\r\nDTEND:20260112T160000Z\r\n\
        ATTENDEE;PARTSTAT=ACCEPTED:mailto:mara@example.invalid\r\n\
        ATTENDEE;PARTSTAT=TENTATIVE:mailto:ann@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[tokio::test]
    async fn a_loaded_series_shows_the_own_answers_and_knows_a_moved_one_by_its_first_start() {
        let found = format!(
            "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\"><d:response>\
             <d:href>/cal/series.ics</d:href><d:propstat><d:prop><d:getetag>\"1\"</d:getetag>\
             <c:calendar-data>{SERIES}</c:calendar-data></d:prop><d:status>HTTP/1.1 200 OK</d:status>\
             </d:propstat></d:response></d:multistatus>"
        );
        let (url, asked) = serve(found, 1);
        let day = |day| Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap();
        let own = ["mailto:Ann@example.invalid".to_owned()];
        let events = CalDavClient::new("ann", "secret")
            .unwrap()
            .fetch_events(&url, "acc", None, &own, day(1), day(31))
            .await
            .unwrap();
        asked.join().unwrap();
        let shown: Vec<_> = events
            .iter()
            .map(|item| {
                let slot = occurrence_from_object_id(&item.event.object_id).unwrap();
                (slot.format("%d %H").to_string(), item.event.response)
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("05 09".to_owned(), ResponseType::NotResponded),
                ("12 09".to_owned(), ResponseType::Tentative),
                ("19 09".to_owned(), ResponseType::NotResponded),
            ]
        );
    }

    #[tokio::test]
    async fn an_answer_to_one_occurrence_is_sent_for_that_one_only() {
        let (url, asked) = serve(SERIES.to_owned(), 2);
        let object_id = format!("{url}series.ics#series#20260119T090000Z");
        CalDavClient::new("ann", "secret")
            .unwrap()
            .update_partstat(
                href_from_object_id(&object_id),
                AnswerFor::Occurrence(occurrence_from_object_id(&object_id).unwrap()),
                None,
                &["mailto:ann@example.invalid".to_owned()],
                "DECLINED",
            )
            .await
            .unwrap();
        let asked = asked.join().unwrap();
        assert!(asked[0].starts_with("GET /cal/series.ics "));
        let (head, sent) = asked[1].split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("PUT /cal/series.ics "));
        assert!(head.to_ascii_lowercase().contains("if-match: \"1\""));
        let answers: Vec<_> = crate::ical::parse_calendar(sent)
            .iter()
            .map(|event| {
                let day = event.start.format("%d").to_string();
                (day, event.attendees[1].partstat.clone().unwrap())
            })
            .collect();
        assert_eq!(
            answers,
            [
                ("05", "NEEDS-ACTION"),
                ("19", "DECLINED"),
                ("12", "TENTATIVE")
            ]
            .map(|(day, answer)| (day.to_owned(), answer.to_owned()))
        );
    }

    #[tokio::test]
    async fn an_event_that_became_a_series_is_not_deleted() {
        let (url, asked) = serve(SERIES.to_owned(), 1);
        let client = CalDavClient::new("ann", "secret").unwrap();
        let deleted = client.delete(&format!("{url}series.ics"), None).await;
        let refused = deleted.unwrap_err().to_string();
        assert!(refused.contains("changed on the server"), "{refused}");
        assert!(asked.join().unwrap()[0].starts_with("GET "));

        let (url, asked) = serve("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_owned(), 2);
        client.delete(&format!("{url}one.ics"), None).await.unwrap();
        assert!(asked.join().unwrap()[1].starts_with("DELETE /cal/one.ics "));
    }

    #[tokio::test]
    async fn an_event_changed_since_it_was_read_is_not_deleted() {
        let one = "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n";
        let client = CalDavClient::new("ann", "secret").unwrap();
        let (url, asked) = serve_statuses(one.to_owned(), vec!["200 OK", "412 Changed"]);
        let deleted = client.delete(&format!("{url}one.ics"), None).await;
        let asked = asked.join().unwrap();
        assert!(asked[1].to_ascii_lowercase().contains("if-match: \"1\""));
        let refused = deleted.unwrap_err().to_string();
        assert!(refused.contains("changed on the server"), "{refused}");
    }

    #[tokio::test]
    async fn an_event_that_is_gone_already_counts_as_deleted() {
        let one = "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n";
        let client = CalDavClient::new("ann", "secret").unwrap();
        for statuses in [vec!["410 Gone"], vec!["200 OK", "410 Gone"]] {
            let (url, asked) = serve_statuses(one.to_owned(), statuses);
            client.delete(&format!("{url}one.ics"), None).await.unwrap();
            asked.join().unwrap();
        }
    }

    #[test]
    fn an_event_that_does_not_name_the_user_has_no_answer_of_theirs() {
        let parsed = &crate::ical::parse_calendar(SERIES)[0];
        let own = ["mailto:nora@example.invalid".to_owned()];
        assert_eq!(own_response(parsed, &own), ResponseType::NotResponded);
    }
}
