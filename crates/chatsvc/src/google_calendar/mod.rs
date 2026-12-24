//! Google Calendar OAuth + REST client for rusty-teams calendar accounts.

mod loopback;
mod merge;
mod oauth;
mod parse;
mod write;

pub use loopback::{allocate_redirect_uri, wait_for_code};
pub use merge::{merge_calendar_events, normalize_join_url};
pub use oauth::{
    AuthPending, GoogleOAuth, TokenBundle, client_from_stored, client_id_from_env, exchange_code,
    refresh_access_token,
};
pub use parse::{parse_calendar_list, parse_google_events};
pub(crate) use write::rrule_until;
pub use write::{
    GoogleEventDraft, google_event_body, google_rsvp_query, google_rsvp_status, rrule_for_repeat,
};

use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Client;
use serde_json::Value;

use crate::calendar::CalendarEvent;
use crate::error::{Error, Result};

const CALENDAR_API: &str = "https://www.googleapis.com/calendar/v3";
const EVENTS_PAGE_SIZE: u32 = 2500;
const MAX_EVENT_PAGES: usize = 20;
const REPLY_TRIES: u32 = 3;
const PRECONDITION_FAILED: u16 = 412;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn http_client() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            session::ensure_crypto_provider();
            Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .timeout(REQUEST_TIMEOUT)
                .build()
                .expect("Google Calendar HTTP client")
        })
        .clone()
}

fn attendees_with_own_reply(event: &Value, status: &str) -> Option<Vec<Value>> {
    let mut attendees = event.get("attendees")?.as_array()?.clone();
    let own = attendees
        .iter_mut()
        .find(|attendee| attendee.get("self").and_then(Value::as_bool) == Some(true))?;
    own["responseStatus"] = Value::String(status.to_owned());
    Some(attendees)
}

pub struct GoogleCalendar {
    client: Client,
    access_token: String,
}

impl GoogleCalendar {
    pub fn new(access_token: impl Into<String>) -> Self {
        GoogleCalendar {
            client: http_client(),
            access_token: access_token.into(),
        }
    }

    pub async fn list_calendars(&self) -> Result<Value> {
        self.get(&format!("{CALENDAR_API}/users/me/calendarList"))
            .await
    }

    pub async fn events(
        &self,
        calendar_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<Vec<CalendarEvent>> {
        let encoded =
            percent_encoding::utf8_percent_encode(calendar_id, percent_encoding::NON_ALPHANUMERIC);
        let url = format!(
            "{CALENDAR_API}/calendars/{encoded}/events?singleEvents=true&orderBy=startTime&maxResults={EVENTS_PAGE_SIZE}&timeMin={}&timeMax={}",
            start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        );
        let mut events = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_EVENT_PAGES {
            let page_url = match &page_token {
                Some(token) => format!(
                    "{url}&pageToken={}",
                    percent_encoding::utf8_percent_encode(
                        token,
                        percent_encoding::NON_ALPHANUMERIC
                    )
                ),
                None => url.clone(),
            };
            let body = self.get(&page_url).await?;
            events.extend(parse_google_events(&body, None, Some(calendar_id)));
            page_token = body
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if page_token.is_none() {
                break;
            }
        }
        events.sort_by_key(|event| (event.start, event.end));
        Ok(events)
    }

    pub async fn insert_event(&self, calendar_id: &str, draft: &GoogleEventDraft) -> Result<Value> {
        let encoded =
            percent_encoding::utf8_percent_encode(calendar_id, percent_encoding::NON_ALPHANUMERIC);
        let url = format!("{CALENDAR_API}/calendars/{encoded}/events?sendUpdates=all");
        self.post(&url, google_event_body(draft)).await
    }

    pub async fn respond(
        &self,
        calendar_id: &str,
        event_id: &str,
        status: &str,
        send_updates: bool,
    ) -> Result<()> {
        let encoded_cal =
            percent_encoding::utf8_percent_encode(calendar_id, percent_encoding::NON_ALPHANUMERIC);
        let encoded_event =
            percent_encoding::utf8_percent_encode(event_id, percent_encoding::NON_ALPHANUMERIC);
        let url = format!(
            "{CALENDAR_API}/calendars/{encoded_cal}/events/{encoded_event}?{}",
            google_rsvp_query(send_updates)
        );
        let event_url = format!("{CALENDAR_API}/calendars/{encoded_cal}/events/{encoded_event}");
        let mut tries_left = REPLY_TRIES;
        loop {
            tries_left -= 1;
            let event = self.get(&event_url).await?;
            let attendees = attendees_with_own_reply(&event, status).ok_or_else(|| {
                Error::UnexpectedAnswer("the event lists no attendee for this account".into())
            })?;
            let body = serde_json::json!({ "attendees": attendees });
            // The whole list goes back, so it must still be the one that was read.
            let etag = event.get("etag").and_then(Value::as_str);
            match self.patch(&url, body, etag).await {
                Err(Error::Session(session::Error::Api {
                    status: PRECONDITION_FAILED,
                    ..
                })) if tries_left > 0 => {}
                result => return result.map(|_| ()),
            }
        }
    }

    pub async fn delete_event(
        &self,
        calendar_id: &str,
        event_id: &str,
        send_updates: bool,
    ) -> Result<()> {
        let encoded_cal =
            percent_encoding::utf8_percent_encode(calendar_id, percent_encoding::NON_ALPHANUMERIC);
        let encoded_event =
            percent_encoding::utf8_percent_encode(event_id, percent_encoding::NON_ALPHANUMERIC);
        let url = format!(
            "{CALENDAR_API}/calendars/{encoded_cal}/events/{encoded_event}?{}",
            google_rsvp_query(send_updates)
        );
        self.delete(&url).await
    }

    async fn get(&self, url: &str) -> Result<Value> {
        let response = self
            .client
            .get(url)
            .bearer_auth(&self.access_token)
            .send()
            .await
            .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
        Self::json_result(url, response).await
    }

    async fn post(&self, url: &str, body: Value) -> Result<Value> {
        let response = self
            .client
            .post(url)
            .bearer_auth(&self.access_token)
            .json(&body)
            .send()
            .await
            .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
        Self::write_result(url, response).await
    }

    async fn patch(&self, url: &str, body: Value, etag: Option<&str>) -> Result<Value> {
        let mut request = self.client.patch(url).bearer_auth(&self.access_token);
        if let Some(etag) = etag {
            request = request.header(reqwest::header::IF_MATCH, etag);
        }
        let response = request
            .json(&body)
            .send()
            .await
            .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
        Self::write_result(url, response).await
    }

    async fn delete(&self, url: &str) -> Result<()> {
        let response = self
            .client
            .delete(url)
            .bearer_auth(&self.access_token)
            .send()
            .await
            .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(());
        }
        let body = response
            .json::<Value>()
            .await
            .unwrap_or_else(|_| Value::Null);
        Err(Error::Session(session::Error::api(status, url, body)))
    }

    /// A write Google accepted stays a success when its answer cannot be read.
    async fn write_result(url: &str, response: reqwest::Response) -> Result<Value> {
        if response.status().is_success() {
            return Ok(response.json().await.unwrap_or(Value::Null));
        }
        Self::json_result(url, response).await
    }

    async fn json_result(url: &str, response: reqwest::Response) -> Result<Value> {
        let status = response.status().as_u16();
        let body = response.json::<Value>().await;
        if !(200..300).contains(&status) {
            return Err(Error::Session(session::Error::api(
                status,
                url,
                body.unwrap_or(Value::Null),
            )));
        }
        body.map_err(|error| Error::UnexpectedAnswer(error.to_string()))
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn a_truncated_success_body_fails_a_read_but_not_a_write() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let _ = socket.read(&mut request).await.unwrap();
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
                    )
                    .await
                    .unwrap();
            }
        });
        let response = http_client().get(&url).send().await.unwrap();
        assert!(GoogleCalendar::json_result(&url, response).await.is_err());
        let response = http_client().post(&url).send().await.unwrap();
        assert!(GoogleCalendar::write_result(&url, response).await.is_ok());
        server.await.unwrap();
    }
}
