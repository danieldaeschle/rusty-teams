//! Read-only: the people's calendars of the signed-in account and this week's entries of the
//! ticked ones. Prints counts only, never a name, address or subject.

use chatsvc::Calendar;
use chatsvc::outlook_people_calendars::{error_summary, read_people_calendars};
use chrono::{Duration, Utc};
use session::{DEFAULT_ENDPOINT, Session, SessionConfig};

#[tokio::main]
async fn main() {
    let endpoint = std::env::var("CDP_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.to_owned());
    let config = SessionConfig {
        native_http: true,
        ..SessionConfig::default()
    };
    let session = Session::connect_with(&endpoint, config)
        .await
        .expect("browser");
    let people = read_people_calendars(&session)
        .await
        .unwrap_or_else(|error| panic!("people: {}", error_summary(&error)))
        .people;
    println!("# people: {}", people.len());
    println!(
        "# ticked: {}, own colour: {}",
        people.iter().filter(|person| person.selected).count(),
        people
            .iter()
            .filter(|person| person.color.is_some())
            .count()
    );
    // All of them: someone who ticked nobody still sees whether calendars load.
    let emails: Vec<String> = people.iter().map(|person| person.email.clone()).collect();
    let start = Utc::now() - Duration::days(3);
    for chunk in emails.chunks(20) {
        let schedules = Calendar::new(&session)
            .schedules(chunk, start, start + Duration::days(7))
            .await
            .unwrap_or_else(|error| panic!("schedules: {}", error_summary(&error)));
        let items = || schedules.iter().flat_map(|schedule| &schedule.items);
        println!(
            "# schedules: {}, refused: {}, entries: {}, with a subject: {}",
            schedules.len(),
            schedules.iter().filter(|one| one.error.is_some()).count(),
            items().count(),
            items().filter(|item| item.subject.is_some()).count()
        );
    }
}
