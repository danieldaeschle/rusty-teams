//! Changes an invited person makes to their own copy of an Outlook event, and the new time they
//! can propose with a reply. Neither touches the organizer's event.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{Method, Request, Scope};

use super::schedule::{
    CALENDARS_SCOPE, GRAPH_TIME_FORMAT, NOT_FOUND, TIME_ZONE, api_error, event_item_url, reply_url,
};
use super::{Calendar, CalendarEvent, Reply, ShowAs};
use crate::cards::CardTransport;
use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventReminder {
    Off,
    MinutesBefore(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventChange {
    ShowAs(ShowAs),
    Reminder(EventReminder),
    Categories(Vec<String>),
}

impl EventChange {
    /// The Graph `PATCH /me/events/{id}` body: only the changed property.
    pub fn body(&self) -> Value {
        match self {
            EventChange::ShowAs(show_as) => json!({"showAs": show_as.graph_value()}),
            EventChange::Reminder(EventReminder::Off) => json!({"isReminderOn": false}),
            EventChange::Reminder(EventReminder::MinutesBefore(minutes)) => json!({
                "isReminderOn": true,
                "reminderMinutesBeforeStart": minutes,
            }),
            EventChange::Categories(names) => json!({"categories": names}),
        }
    }

    pub fn apply(&self, event: &mut CalendarEvent) {
        match self {
            EventChange::ShowAs(show_as) => event.show_as = *show_as,
            EventChange::Reminder(reminder) => event.reminder = Some(*reminder),
            EventChange::Categories(names) => event.categories = names.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProposedTime {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

/// Graph answers 400 to a proposal without `sendResponse`, so the organizer is always told.
fn proposal_body(time: ProposedTime, comment: &str) -> Value {
    let moment = |moment: DateTime<Utc>| {
        json!({
            "dateTime": moment.format(GRAPH_TIME_FORMAT).to_string(),
            "timeZone": TIME_ZONE,
        })
    };
    json!({
        "comment": comment,
        "sendResponse": true,
        "proposedNewTime": {"start": moment(time.start), "end": moment(time.end)},
    })
}

impl<T: CardTransport> Calendar<T> {
    /// `ical_uid` finds the event when its id is unknown to Graph. Leave it out for an
    /// occurrence: the whole series shares it.
    pub async fn change_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        change: &EventChange,
    ) -> Result<()> {
        self.write_event(event_id, ical_uid, |id| {
            Request::with_body(Method::Patch, event_item_url(id), change.body())
        })
        .await
    }

    /// `reply` is Tentative or Decline: Graph takes no proposal with an accept.
    pub async fn propose_new_time(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        reply: Reply,
        time: ProposedTime,
        comment: &str,
    ) -> Result<()> {
        self.write_event(event_id, ical_uid, |id| {
            Request::with_body(
                Method::Post,
                reply_url(id, reply),
                proposal_body(time, comment),
            )
        })
        .await
    }

    async fn write_event(
        &self,
        event_id: &str,
        ical_uid: Option<&str>,
        request: impl Fn(&str) -> Request,
    ) -> Result<()> {
        let scope = || Scope::graph(CALENDARS_SCOPE);
        let answer = self.transport.send(request(event_id), scope()).await?;
        if answer.is_success() {
            return Ok(());
        }
        let Some(ical_uid) = ical_uid.filter(|_| answer.status == NOT_FOUND) else {
            return Err(api_error(answer, &request(event_id).url));
        };
        let graph_id = self.graph_event_id(ical_uid).await?;
        let retried = self.transport.send(request(&graph_id), scope()).await?;
        if retried.is_success() {
            return Ok(());
        }
        Err(api_error(retried, &request(&graph_id).url))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use chrono::TimeZone;

    use super::*;

    struct Scripted {
        answers: Mutex<Vec<(u16, Value)>>,
        sent: Mutex<Vec<(Method, String, Option<Value>)>>,
    }

    impl CardTransport for Scripted {
        async fn send(&self, request: Request, _: Scope) -> Result<session::ApiResponse> {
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

    fn calendar(answers: Vec<(u16, Value)>) -> Calendar<Scripted> {
        let transport = Scripted {
            answers: Mutex::new(answers),
            sent: Mutex::new(Vec::new()),
        };
        Calendar::with_transport(transport, "emea")
    }

    #[test]
    fn a_change_sends_only_its_own_property() {
        assert_eq!(
            EventChange::ShowAs(ShowAs::OutOfOffice).body(),
            json!({"showAs": "oof"})
        );
        assert_eq!(
            EventChange::Reminder(EventReminder::Off).body(),
            json!({"isReminderOn": false})
        );
        assert_eq!(
            EventChange::Reminder(EventReminder::MinutesBefore(0)).body(),
            json!({"isReminderOn": true, "reminderMinutesBeforeStart": 0})
        );
        assert_eq!(
            EventChange::Categories(Vec::new()).body(),
            json!({"categories": []})
        );
    }

    #[tokio::test]
    async fn an_id_graph_does_not_know_is_looked_up_once() {
        let calendar = calendar(vec![
            (404, Value::Null),
            (200, json!({"value": [{"id": "graph-id"}]})),
            (200, json!({})),
        ]);
        calendar
            .change_event("teams-id", Some("uid"), &EventChange::ShowAs(ShowAs::Free))
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert!(sent[0].1.ends_with("/me/events/teams-id"));
        assert!(sent[2].1.ends_with("/me/events/graph-id"));
        assert_eq!(sent[2].0, Method::Patch);
    }

    #[tokio::test]
    async fn an_occurrence_is_never_looked_up_by_the_series_uid() {
        let calendar = calendar(vec![(404, Value::Null)]);
        assert!(
            calendar
                .change_event("occurrence", None, &EventChange::ShowAs(ShowAs::Free))
                .await
                .is_err()
        );
        assert_eq!(calendar.transport.sent.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_proposal_always_tells_the_organizer() {
        let calendar = calendar(vec![(202, Value::Null)]);
        let time = ProposedTime {
            start: Utc.with_ymd_and_hms(2026, 10, 14, 9, 30, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, 14, 10, 0, 0).unwrap(),
        };
        calendar
            .propose_new_time("event", None, Reply::Tentative, time, "Later?")
            .await
            .unwrap();
        let sent = calendar.transport.sent.lock().unwrap();
        assert!(sent[0].1.ends_with("/me/events/event/tentativelyAccept"));
        assert_eq!(
            sent[0].2,
            Some(json!({
                "comment": "Later?",
                "sendResponse": true,
                "proposedNewTime": {
                    "start": {"dateTime": "2026-10-14T09:30:00", "timeZone": "UTC"},
                    "end": {"dateTime": "2026-10-14T10:00:00", "timeZone": "UTC"},
                },
            }))
        );
    }
}
