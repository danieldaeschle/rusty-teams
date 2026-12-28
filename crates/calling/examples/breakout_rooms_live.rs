//! Creates an empty meeting of your own and runs every request for breakout rooms once.
//! Nobody is invited. Hide the meeting chats afterwards with `cleanup_test_chats`.

use calling::breakout_rooms::{self, BreakoutRoom, RoomPerson, RoomSettings, RoomsRequest};
use calling::relay::ic3_scope;
use calling::signaling::{CHATSVC_REGION, MeetingTarget, fetch_self};
use serde_json::{Value, json};
use session::{DEFAULT_ENDPOINT, Method, Request, SPACES, Scope, Session};

fn named<'a>(value: &'a Value, wanted: &str) -> Option<&'a str> {
    match value {
        Value::Object(map) => map.iter().find_map(|(key, inner)| {
            let text = inner.as_str().filter(|text| !text.is_empty());
            text.filter(|_| key.eq_ignore_ascii_case(wanted))
                .or_else(|| named(inner, wanted))
        }),
        Value::Array(items) => items.iter().find_map(|item| named(item, wanted)),
        _ => None,
    }
}

/// The chat of a new meeting names its tenant a moment after the meeting exists.
async fn owner(session: &Session, thread_id: &str) -> (String, Option<String>) {
    let url = format!(
        "https://teams.cloud.microsoft/api/chatsvc/{CHATSVC_REGION}/v1/users/ME/conversations/{}?view=msnp24Equivalent",
        thread_id.replace(':', "%3A").replace('@', "%40")
    );
    for _ in 0..15 {
        if let Ok(answer) = session.send(Request::get(url.clone()), &ic3_scope()).await {
            let properties = &answer.body["properties"];
            let meeting: Value = match &properties["meeting"] {
                Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
                other => other.clone(),
            };
            let tenant = named(&meeting, "tenantId").or(properties["addedByTenantId"].as_str());
            if let Some(tenant) = tenant {
                let organizer = named(&meeting, "organizerId").map(str::to_owned);
                return (tenant.to_owned(), organizer);
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    panic!("the meeting chat names no tenant");
}

async fn step(
    session: &Session,
    meeting: &MeetingTarget,
    label: &str,
    request: RoomsRequest,
) -> Vec<BreakoutRoom> {
    let started = std::time::Instant::now();
    match breakout_rooms::run(session, meeting, &request).await {
        Ok(answer) => {
            let rooms = answer.rooms.iter();
            let rooms: Vec<_> = rooms
                .map(|room| (&room.name, room.people.len(), room.open))
                .collect();
            println!(
                "{label}: ok after {:?}, {rooms:?}, limit {}",
                started.elapsed(),
                answer.settings.minutes
            );
            answer.rooms
        }
        Err(error) => {
            let reason = error.to_string();
            let status: String = reason.chars().take(600).collect();
            println!("{label}: failed, {status}");
            Vec::new()
        }
    }
}

#[tokio::main]
async fn main() {
    let endpoint = std::env::var("CDP_ENDPOINT").unwrap_or_else(|_| DEFAULT_ENDPOINT.to_owned());
    let session = Session::connect(&endpoint).await.expect("a session");
    let me = fetch_self(&session).await.expect("own identity");
    let url = format!(
        "https://teams.cloud.microsoft/api/mt/{CHATSVC_REGION}/beta/me/calendarEvents/privateMeeting/schedulingService/create"
    );
    let body = json!({"meetingType": "MeetNow", "isStreamEnabled": false, "subject": "Native client test", "unhideChatThread": true});
    let scope = Scope::new(SPACES, "user_impersonation");
    let created = session
        .request(Method::Post, &url, &scope, Some(body))
        .await
        .expect("a meeting");
    let text = |key: &str| {
        let text = named(&created.body, key);
        text.unwrap_or_else(|| panic!("no {key} in the answer"))
            .to_owned()
    };
    let thread_id = text("threadId");
    let (tenant_id, organizer_id) = owner(&session, &thread_id).await;
    let meeting = MeetingTarget {
        thread_id,
        message_id: None,
        tenant_id,
        organizer_id: organizer_id.unwrap_or_else(|| me.object_id.clone()),
        meeting_data: None,
    };
    let run = |label, request| step(&session, &meeting, label, request);
    run("load", RoomsRequest::Load).await;
    let own = RoomPerson {
        mri: format!("8:orgid:{}", me.object_id),
        upn: None,
    };
    let create = RoomsRequest::Create {
        names: vec!["Room 1".into(), "Room 2".into()],
        people: vec![Vec::new(), Vec::new()],
    };
    let mut rooms = run("create", create).await;
    rooms.truncate(1);
    if let Some(room) = rooms.first_mut() {
        room.name = "Renamed".into();
    }
    run("rename", RoomsRequest::Change(rooms.clone())).await;
    if let Some(room) = rooms.first_mut() {
        room.people = vec![own.clone()];
    }
    run("assign without upn", RoomsRequest::Change(rooms.clone())).await;
    if let (Some(room), Ok(upn)) = (rooms.first_mut(), std::env::var("OWN_UPN")) {
        room.people = vec![RoomPerson {
            upn: Some(upn),
            ..own
        }];
        run("assign with upn", RoomsRequest::Change(rooms.clone())).await;
    }
    let add = RoomsRequest::Add {
        name: "Room 3".into(),
    };
    let rooms = run("add", add).await;
    let all: Vec<_> = rooms.iter().map(|room| room.target.clone()).collect();
    let mut settings = RoomSettings::default();
    settings.minutes = 95;
    settings.return_to_main = true;
    run("settings", RoomsRequest::SaveSettings(settings)).await;
    run("open", RoomsRequest::Open(all.clone())).await;
    let announce = RoomsRequest::Announce {
        rooms: all.clone(),
        message: "Native client test".into(),
    };
    run("announce", announce).await;
    run("close", RoomsRequest::Close(all.clone())).await;
    if let Some(room) = all.last() {
        run("delete", RoomsRequest::Delete(room.clone())).await;
    }
    run("delete all", RoomsRequest::DeleteAll).await;
}
