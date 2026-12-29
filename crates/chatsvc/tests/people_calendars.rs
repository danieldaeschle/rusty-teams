use std::sync::{Arc, Mutex};

use chatsvc::outlook_people_calendars::{PeopleList, read_people_calendars};
use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, OpenedTab, Session, SessionConfig, TabChannel, Transport,
};

#[derive(Clone)]
struct MailboxTab {
    list: (u16, Value),
    calendar_view: (u16, Value),
    unexpected: Arc<Mutex<Vec<String>>>,
}

impl MailboxTab {
    fn answer(&self, expression: &str) -> Value {
        let Some((_, rest)) = expression.rsplit_once(r#""url":""#) else {
            return json!({});
        };
        let url = rest.split('"').next().unwrap_or_default();
        let (status, body) = if url.contains("action=GetCalendarFoldersV2&") {
            self.list.clone()
        } else if url.contains("action=GetUserConfiguration&") {
            (200, json!({}))
        } else if url.contains("/v2.1/me/calendars/calendarView?") {
            self.calendar_view.clone()
        } else {
            self.unexpected.lock().unwrap().push(url.to_owned());
            (400, Value::Null)
        };
        json!({"results": [{"status": status, "body": body, "retryAfter": null}]})
    }
}

impl Transport for MailboxTab {
    fn check(&self) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, _: App, events: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
        let page = self.clone();
        Box::pin(async move {
            let mut tab = TabChannel::new(events);
            tokio::spawn(async move {
                while let Some(call) = tab.commands.recv().await {
                    let value = page.answer(call.params["expression"].as_str().unwrap_or_default());
                    call.respond(Ok(json!({"result": {"value": value}})));
                }
            });
            Ok(Some((tab.control, tab.events)))
        })
    }

    fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
        Box::pin(async { Ok(Diagnosis::default()) })
    }
}

#[tokio::test]
async fn an_on_premises_mailbox_has_no_peoples_calendars_and_no_error() {
    let mailbox = MailboxTab {
        list: (500, Value::Null),
        calendar_view: (
            401,
            json!({"message": "Failed to execute Office365 backend request GetCalendarViewRequest_User. Response Status Code: Unauthorized"}),
        ),
        unexpected: Arc::default(),
    };
    let session = Session::with_transport(Arc::new(mailbox.clone()), SessionConfig::default())
        .await
        .unwrap();

    let people = read_people_calendars(&session).await;

    assert_eq!(*mailbox.unexpected.lock().unwrap(), Vec::<String>::new());
    assert_eq!(people.unwrap(), PeopleList::default());
}
