//! The calendar of Teams Free. Creating, answering and changing meetings needs captures (#2394).

use chrono::{DateTime, Utc};
use session::{Request, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::hosts::CALENDAR_VIEW;
use super::protocol::{PersonalOperation, PersonalProtocol};
use crate::calendar::{CalendarEvent, CalendarSource, QUERY_TIME_FORMAT, events_of};
use crate::error::{Error, Result};
use crate::messages::{MessageTransport, ensure_success};

pub async fn calendar_view(
    session: &Session,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>> {
    PersonalProtocol::new()
        .ensure_researched(PersonalOperation::CalendarView)
        .map_err(Error::from)?;
    view_with(&PersonalCookieTransport::new(session), start, end).await
}

async fn view_with<T: MessageTransport>(
    transport: &T,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<CalendarEvent>> {
    let url = format!(
        "{CALENDAR_VIEW}?StartDate={}&EndDate={}&shouldDecryptData=false",
        start.format(QUERY_TIME_FORMAT),
        end.format(QUERY_TIME_FORMAT),
    );
    let answer = transport.send(Request::get(url)).await?;
    ensure_success(&answer)?;
    let mut events = events_of(&answer.body, CALENDAR_VIEW)?;
    for event in &mut events {
        event.source = CalendarSource::Personal;
        event.sources = vec![CalendarSource::Personal];
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use chrono::TimeZone as _;
    use serde_json::{Value, json};
    use session::ApiResponse;

    use super::*;

    struct Canned(Value, Mutex<Vec<String>>);

    impl MessageTransport for Canned {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            self.1.lock().unwrap().push(request.url);
            Ok(ApiResponse {
                status: 200,
                body: self.0.clone(),
                retry_after: None,
            })
        }
    }

    #[tokio::test]
    async fn the_meetings_of_teams_free_can_be_joined_and_not_changed() {
        let canned = Canned(
            json!({"type": "CalendarEvent", "value": [{
                "objectId": "event-1",
                "startTime": "2027-01-04T09:00:00+00:00",
                "endTime": "2027-01-04T09:30:00+00:00",
                "subject": "Board games",
                "isOnlineMeeting": true,
                "isOrganizer": true,
                "myResponseType": "Organizer",
                "skypeTeamsData": "{\"cid\":\"19:meeting@thread.v2\"}",
                "skypeTeamsMeetingUrl": "https://teams.live.com/meet/1?p=x",
            }]}),
            Mutex::default(),
        );
        let day = |day| Utc.with_ymd_and_hms(2027, 1, day, 0, 0, 0).unwrap();
        let events = view_with(&canned, day(4), day(5)).await.unwrap();
        assert_eq!(
            canned.1.into_inner().unwrap(),
            [format!(
                "{CALENDAR_VIEW}?StartDate=2027-01-04T00:00:00Z&EndDate=2027-01-05T00:00:00Z&shouldDecryptData=false"
            )]
        );
        assert_eq!(events[0].subject, "Board games");
        assert_eq!(
            events[0].join_url.as_deref(),
            Some("https://teams.live.com/meet/1?p=x")
        );
        assert_eq!(events[0].thread_id.as_deref(), Some("19:meeting@thread.v2"));
        assert!(events[0].source.is_read_only());
    }

    #[tokio::test]
    async fn an_answer_without_a_list_is_not_an_empty_calendar() {
        let canned = Canned(json!({"error": "x"}), Mutex::default());
        let now = Utc::now();
        assert!(view_with(&canned, now, now).await.is_err());
    }
}
