use std::sync::{Arc, Mutex};

use chatsvc::Result;
use chatsvc::outlook_people_calendars::{PeopleList, read_people_calendars};
use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, OpenedTab, Session, SessionConfig, TabChannel, Transport,
};

#[derive(Clone, Default)]
struct MailboxTab {
    list: (u16, Value),
    calendar_view: Option<(u16, Value)>,
    /// The mailbox settings Teams web reads first; none answers 200.
    settings: Option<(u16, Value)>,
    checks: Arc<Mutex<Vec<String>>>,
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
            (self.list.0, json!({}))
        } else if url.ends_with("/beta/users/mailboxSettings") {
            self.settings.clone().unwrap_or((200, json!({})))
        } else {
            self.checks.lock().unwrap().push(url.to_owned());
            let Some(answer) = self.calendar_view.clone() else {
                return Value::Null;
            };
            answer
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

async fn read(mailbox: &MailboxTab) -> Result<PeopleList> {
    let session = Session::with_transport(Arc::new(mailbox.clone()), SessionConfig::default())
        .await
        .unwrap();
    read_people_calendars(&session).await
}

#[tokio::test]
async fn an_on_premises_mailbox_has_no_peoples_calendars_and_no_error() {
    let mailbox = MailboxTab {
        list: (500, Value::Null),
        calendar_view: Some((
            401,
            json!({"message": "Failed to execute Office365 backend request GetCalendarViewRequest_User. Response Status Code: Unauthorized"}),
        )),
        ..MailboxTab::default()
    };

    let people = read(&mailbox).await;

    let checks = mailbox.checks.lock().unwrap().clone();
    let [check] = checks.as_slice() else {
        panic!("{checks:?}")
    };
    let (path, range) = check.split_once("?startDate=").unwrap();
    let (start, end) = range.split_once("&endDate=").unwrap();
    assert_eq!(
        path,
        "https://teams.cloud.microsoft/api/mt/emea/v2.1/me/calendars/calendarView"
    );
    assert!(start < end, "{check}");
    let people = people.unwrap();
    assert!(people.on_premises);
    assert!(people.groups.is_empty() && people.people.is_empty());
}

#[tokio::test]
async fn a_mailbox_without_settings_has_no_peoples_calendars_and_no_error() {
    // The calendar view of such a mailbox answers 500, not the 401 refusal.
    let mailbox = MailboxTab {
        list: (500, Value::Null),
        settings: Some((204, Value::Null)),
        calendar_view: Some((500, json!({"errorCode": "HttpRequestFailed"}))),
        ..MailboxTab::default()
    };

    let people = read(&mailbox).await.unwrap();

    assert!(people.on_premises);
    assert!(people.groups.is_empty() && people.people.is_empty());
    assert_eq!(*mailbox.checks.lock().unwrap(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn a_failed_list_stays_an_error_without_a_mailbox_refusal() {
    let cases = [
        ("calendar loads", Some((200, json!({"value": []})))),
        ("403", Some((403, Value::Null))),
        ("404", Some((404, Value::Null))),
        (
            "ordinary 401",
            Some((401, json!({"message": "Unauthorized"}))),
        ),
        ("failed check", None),
    ];
    for (case, calendar_view) in cases {
        let mailbox = MailboxTab {
            list: (500, Value::Null),
            calendar_view,
            ..MailboxTab::default()
        };

        let people = read(&mailbox).await;

        assert!(
            people
                .as_ref()
                .is_err_and(|error| error.to_string().contains("GetCalendarFoldersV2: HTTP 500")),
            "{case}: {people:?}"
        );
    }
}

#[tokio::test]
async fn a_loaded_list_shows_its_people_without_asking_the_calendar() {
    let person = json!({
        "__type": "LinkedCalendarEntry:#Exchange",
        "ItemId": {"Id": "ada"},
        "OwnerEmailAddress": "ada@example.com",
    });
    let mailbox = MailboxTab {
        list: (
            200,
            json!({"CalendarGroups": [{"GroupType": 2, "Calendars": [person]}]}),
        ),
        ..MailboxTab::default()
    };

    let people = read(&mailbox).await.unwrap().people;

    let emails: Vec<&str> = people.iter().map(|person| person.email.as_str()).collect();
    assert_eq!(emails, ["ada@example.com"]);
    assert_eq!(*mailbox.checks.lock().unwrap(), Vec::<String>::new());
}
