//! The rooms of a meeting for the organizer and the presenters who manage them: create, fill, open and close them.

use serde_json::{Value, json};
use session::{Method, Request, SPACES, Scope, Session};

use crate::error::{Error, Result};
use crate::signaling::{CHATSVC_REGION, MeetingTarget};
use crate::whiteboard::encoded;

const ROOMS_SCOPE: &str = "user_impersonation";
const HOST: &str = "https://teams.cloud.microsoft";
pub const MOST_ROOMS: usize = 50;
/// How many people of a meeting Teams asks for (`totalParticipantsLimit`).
const MOST_INVITED: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomPerson {
    pub mri: String,
    pub upn: Option<String>,
}

impl RoomPerson {
    fn from_wire(value: &Value) -> Option<Self> {
        let upn = value["upn"].as_str().filter(|upn| !upn.is_empty());
        Some(RoomPerson {
            mri: value["mri"].as_str()?.to_owned(),
            upn: upn.map(str::to_owned),
        })
    }

    fn wire(&self) -> Value {
        let mut wire = json!({"mri": self.mri});
        if let Some(upn) = &self.upn {
            wire["upn"] = json!(upn);
        }
        if let Some(object_id) = self.mri.strip_prefix("8:orgid:") {
            wire["objectId"] = json!(object_id);
        }
        wire
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakoutRoom {
    pub name: String,
    pub target: MeetingTarget,
    pub people: Vec<RoomPerson>,
    pub open: bool,
    restrict_chat_access: bool,
}

impl BreakoutRoom {
    /// A closed room without people.
    pub fn new(name: String, target: MeetingTarget) -> Self {
        BreakoutRoom {
            name,
            target,
            people: Vec::new(),
            open: false,
            restrict_chat_access: true,
        }
    }

    fn change(&self) -> Value {
        json!({
            "coordinates": coordinates_wire(&self.target),
            "roomName": self.name,
            "participants": people_wire(&self.people),
            "settings": {"restrictChatAccess": self.restrict_chat_access},
        })
    }
}

fn people_wire(people: &[RoomPerson]) -> Vec<Value> {
    people.iter().map(RoomPerson::wire).collect()
}

/// What the organizer sets for all rooms. The service answers `{}` until somebody saved it once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomSettings {
    pub choose_own_room: bool,
    pub return_to_main: bool,
    pub move_automatically: bool,
    /// Zero stands for no limit.
    pub minutes: u32,
    managers: Value,
}

impl Default for RoomSettings {
    fn default() -> Self {
        RoomSettings {
            choose_own_room: false,
            return_to_main: false,
            move_automatically: true,
            minutes: 0,
            managers: Value::Null,
        }
    }
}

fn flag(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(set) => Some(*set),
        Value::String(text) => Some(text.eq_ignore_ascii_case("true")),
        _ => None,
    }
}

fn minutes_of(duration: &str) -> u32 {
    let mut parts = duration.split(':').map(|part| part.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(hours), Some(minutes)) => hours * 60 + minutes,
        _ => 0,
    }
}

impl RoomSettings {
    /// The presenters who may manage the rooms as well.
    pub fn managers(&self) -> Vec<RoomPerson> {
        let managers = self.managers.as_array().into_iter().flatten();
        managers.filter_map(RoomPerson::from_wire).collect()
    }

    /// Leaves what Teams sent for the other managers as it is.
    pub fn set_manager(&mut self, person: &RoomPerson, manages: bool) {
        let mut managers = self.managers.as_array().cloned().unwrap_or_default();
        managers.retain(|manager| manager["mri"] != person.mri.as_str());
        if manages {
            managers.push(person.wire());
        }
        self.managers = Value::Array(managers);
    }

    pub fn clear_managers(&mut self) {
        if self.managers.is_array() {
            self.managers = json!([]);
        }
    }

    pub fn from_response(body: &Value) -> Self {
        let extension = &body["extensionData"];
        let unset = RoomSettings::default();
        RoomSettings {
            choose_own_room: flag(&body["allowUsersToSelectBreakoutRoom"])
                .unwrap_or(unset.choose_own_room),
            return_to_main: flag(&extension["allowJoinBackToMainMeeting"])
                .unwrap_or(unset.return_to_main),
            move_automatically: flag(&extension["allowMoveParticipantsAutomatically"])
                .unwrap_or(unset.move_automatically),
            minutes: body["roomDuration"].as_str().map_or(0, minutes_of),
            managers: body["managers"].clone(),
        }
    }

    pub fn body(&self) -> Value {
        let mut body = json!({
            "allowUsersToSelectBreakoutRoom": self.choose_own_room,
            "roomDuration": format!("{:02}:{:02}:00", self.minutes / 60, self.minutes % 60),
            "extensionData": {
                "allowJoinBackToMainMeeting": self.return_to_main.to_string(),
                "allowMoveParticipantsAutomatically": self.move_automatically.to_string(),
            },
        });
        if self.managers.is_array() {
            body["managers"] = self.managers.clone();
        }
        body
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MeetingRooms {
    pub rooms: Vec<BreakoutRoom>,
    pub settings: RoomSettings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomsRequest {
    Load,
    /// One list of people for each new room.
    Create {
        names: Vec<String>,
        people: Vec<Vec<RoomPerson>>,
    },
    Add {
        name: String,
    },
    /// Renamed rooms and rooms with other people in them.
    Change(Vec<BreakoutRoom>),
    Delete(MeetingTarget),
    DeleteAll,
    Open(Vec<MeetingTarget>),
    Close(Vec<MeetingTarget>),
    Announce {
        rooms: Vec<MeetingTarget>,
        message: String,
    },
    SaveSettings(RoomSettings),
}

fn thread_wire(thread_id: &str) -> String {
    thread_id.replace(':', "_")
}

fn thread_from_wire(thread: &str) -> String {
    match thread.strip_prefix("19_") {
        Some(rest) => format!("19:{rest}"),
        None => thread.to_owned(),
    }
}

fn message_of(target: &MeetingTarget) -> &str {
    target.message_id.as_deref().unwrap_or("0")
}

fn coordinates_wire(target: &MeetingTarget) -> Value {
    json!({
        "tenantId": target.tenant_id,
        "organizerId": target.organizer_id,
        "threadId": thread_wire(&target.thread_id),
        "messageId": message_of(target),
    })
}

fn path_of(target: &MeetingTarget) -> String {
    format!(
        "{}/{}/{}/{}",
        encoded(&target.tenant_id),
        encoded(&target.organizer_id),
        encoded(&thread_wire(&target.thread_id)),
        encoded(message_of(target)),
    )
}

fn room_url(action: &str, target: &MeetingTarget) -> String {
    format!(
        "{HOST}/api/mt/{CHATSVC_REGION}/beta/breakoutRoom/{action}{}",
        path_of(target)
    )
}

fn rooms_wire(rooms: &[MeetingTarget]) -> Vec<Value> {
    rooms
        .iter()
        .map(|room| json!({"coordinates": coordinates_wire(room)}))
        .collect()
}

pub fn create_body(names: &[String], people: &[Vec<RoomPerson>]) -> Value {
    let preconfiguration: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let people = people.get(index).map_or(&[][..], Vec::as_slice);
            json!({"name": name, "participants": people_wire(people)})
        })
        .collect();
    json!({
        "breakoutRoomConfigurations": {"roomCount": names.len()},
        "preconfiguration": preconfiguration,
    })
}

pub fn add_body(name: &str) -> Value {
    json!({"name": name, "participants": []})
}

pub fn change_body(rooms: &[BreakoutRoom]) -> Value {
    rooms.iter().map(BreakoutRoom::change).collect()
}

/// With the new timer flow the people move themselves when their room opens or closes.
pub fn open_body(rooms: &[MeetingTarget]) -> Value {
    json!({"rooms": rooms_wire(rooms), "useNewTimerFlow": true})
}

pub fn close_body(rooms: &[MeetingTarget]) -> Value {
    json!({"rooms": rooms_wire(rooms)})
}

pub fn announce_body(rooms: &[MeetingTarget], message: &str) -> Value {
    let threads: Vec<&str> = rooms.iter().map(|room| room.thread_id.as_str()).collect();
    json!({"roomThreadIds": threads, "message": message})
}

/// The address and body of one request; `None` when it only reads.
pub fn write_of(
    request: &RoomsRequest,
    meeting: &MeetingTarget,
) -> Option<(Method, String, Option<Value>)> {
    Some(match request {
        RoomsRequest::Load => return None,
        RoomsRequest::Create { names, people } => (
            Method::Post,
            room_url("", meeting),
            Some(create_body(names, people)),
        ),
        RoomsRequest::Add { name } => (
            Method::Post,
            room_url("add/", meeting),
            Some(add_body(name)),
        ),
        RoomsRequest::Change(rooms) => (
            Method::Put,
            room_url("bulk/", meeting),
            Some(change_body(rooms)),
        ),
        RoomsRequest::Delete(room) => (Method::Delete, room_url("", room), None),
        RoomsRequest::DeleteAll => (Method::Delete, room_url("rooms/all/", meeting), None),
        RoomsRequest::Open(rooms) => (
            Method::Post,
            room_url("open/", meeting),
            Some(open_body(rooms)),
        ),
        RoomsRequest::Close(rooms) => (
            Method::Post,
            room_url("close/", meeting),
            Some(close_body(rooms)),
        ),
        RoomsRequest::Announce { rooms, message } => (
            Method::Post,
            room_url("announce/", meeting),
            Some(announce_body(rooms, message)),
        ),
        RoomsRequest::SaveSettings(settings) => (
            Method::Put,
            room_url("settings/", meeting),
            Some(settings.body()),
        ),
    })
}

pub fn rooms_of(body: &Value) -> Vec<BreakoutRoom> {
    let list = ["breakoutRoomMeetings", "breakoutMeetings", "breakoutRooms"]
        .iter()
        .find_map(|key| body[*key].as_array());
    list.into_iter()
        .flatten()
        .filter_map(|room| {
            let text = |key: &str| room[key].as_str().or_else(|| body[key].as_str());
            let people: Vec<RoomPerson> = room["participants"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(RoomPerson::from_wire)
                .collect();
            let restrict_chat_access = room["restrictChatAccess"].as_bool().unwrap_or(true);
            Some(BreakoutRoom {
                name: room["roomName"].as_str().unwrap_or_default().to_owned(),
                target: MeetingTarget {
                    thread_id: thread_from_wire(room["threadId"].as_str()?),
                    message_id: Some(room["messageId"].as_str().unwrap_or("0").to_owned()),
                    tenant_id: text("tenantId")?.to_owned(),
                    organizer_id: text("organizerId")?.to_owned(),
                    meeting_data: None,
                },
                open: !people.is_empty() && !restrict_chat_access,
                people,
                restrict_chat_access,
            })
        })
        .collect()
}

/// Somebody who can get a room before the meeting. Teams may know only their address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvitedPerson {
    pub email: String,
    pub mri: Option<String>,
}

/// Which event the meeting belongs to: its iCal id, or without one its id in the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeetingEvent {
    ICalUid(String),
    Id(String),
}

pub fn invited_url(meeting: &MeetingTarget, event: &MeetingEvent) -> String {
    let (name, id) = match event {
        MeetingEvent::ICalUid(id) => ("iCalUid", id),
        MeetingEvent::Id(id) => ("calendarEventId", id),
    };
    format!(
        "{}?{name}={}&userThreshold={MOST_INVITED}",
        room_url("assignees/", meeting),
        encoded(id)
    )
}

/// Without an address Teams does not show somebody.
pub fn invited_of(body: &Value) -> Vec<InvitedPerson> {
    let text = |person: &Value, key: &str| {
        let text = person[key].as_str().filter(|text| !text.is_empty());
        text.map(str::to_owned)
    };
    let list = body.as_array().into_iter().flatten();
    list.filter_map(|person| {
        Some(InvitedPerson {
            email: text(person, "email")?,
            mri: text(person, "mri"),
        })
    })
    .collect()
}

pub async fn invited(
    session: &Session,
    meeting: &MeetingTarget,
    event: &MeetingEvent,
) -> Result<Vec<InvitedPerson>> {
    let url = invited_url(meeting, event);
    let answer = send(session, Method::Get, &url, None).await?;
    Ok(invited_of(&answer.body))
}

/// Personal accounts, guests without an account and people without a Teams id get no room
/// (`unassignableMRIsRegex` in Teams web).
pub fn can_get_room(mri: &str) -> bool {
    mri.strip_prefix("8:")
        .is_some_and(|id| id.contains(':') && !id.starts_with("live") && !id.starts_with("guest"))
}

fn scope() -> Scope {
    Scope::new(SPACES, ROOMS_SCOPE)
}

async fn send(
    session: &Session,
    method: Method,
    url: &str,
    body: Option<Value>,
) -> Result<session::ApiResponse> {
    let url = chatsvc::endpoints::resolve(session).await.rewrite_url(url);
    let request = match body {
        Some(body) => Request::with_body(method, url, body),
        None => {
            let mut request = Request::get(url);
            request.method = method;
            request
        }
    };
    session.send(request, &scope()).await.map_err(Error::from)
}

/// A meeting that never had rooms or settings answers 404.
fn or_empty(answer: Result<session::ApiResponse>) -> Result<Value> {
    match answer {
        Ok(response) => Ok(response.body),
        Err(Error::Session(session::Error::Api { status: 404, .. })) => Ok(Value::Null),
        Err(error) => Err(error),
    }
}

pub async fn fetch(session: &Session, meeting: &MeetingTarget) -> Result<MeetingRooms> {
    let (rooms_url, settings_url) = (room_url("bulk/", meeting), room_url("settings/", meeting));
    let (rooms, settings) = tokio::join!(
        send(session, Method::Get, &rooms_url, None),
        send(session, Method::Get, &settings_url, None),
    );
    Ok(MeetingRooms {
        rooms: rooms_of(&or_empty(rooms)?),
        settings: RoomSettings::from_response(&or_empty(settings)?),
    })
}

/// One change, then the rooms as the service has them now.
pub async fn run(
    session: &Session,
    meeting: &MeetingTarget,
    request: &RoomsRequest,
) -> Result<MeetingRooms> {
    if let Some((method, url, body)) = write_of(request, meeting) {
        send(session, method, &url, body).await?;
    }
    fetch(session, meeting).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed() -> Value {
        json!({"tenantId": "tenant", "organizerId": "organizer", "breakoutRoomMeetings": [
            {"roomName": "Room 1", "threadId": "19_meeting_one@thread.v2", "messageId": "0",
             "participants": [{"mri": "8:orgid:bo", "upn": "bo@example.com"}], "restrictChatAccess": false},
            {"roomName": "Room 2", "threadId": "19:meeting_two@thread.v2", "messageId": "0",
             "participants": [], "restrictChatAccess": true, "organizerId": "other"},
        ]})
    }

    #[test]
    fn the_rooms_are_read_with_their_meeting_and_people() {
        let rooms = rooms_of(&listed());
        assert_eq!(rooms.len(), 2);
        assert_eq!(rooms[0].target.thread_id, "19:meeting_one@thread.v2");
        assert_eq!(rooms[0].target.organizer_id, "organizer");
        assert_eq!(rooms[0].people[0].mri, "8:orgid:bo");
        assert!(rooms[0].open);
        assert!(!rooms[1].open);
        assert_eq!(rooms[1].target.organizer_id, "other");
        assert!(rooms_of(&Value::Null).is_empty());
    }

    #[test]
    fn a_request_names_the_meeting_as_teams_does() {
        let meeting = &rooms_of(&listed())[0].target;
        let (_, url, _) = write_of(&RoomsRequest::Open(Vec::new()), meeting).unwrap();
        let path = "/beta/breakoutRoom/open/tenant/organizer/19_meeting_one%40thread.v2/0";
        assert!(url.ends_with(path), "{url}");
        assert!(write_of(&RoomsRequest::Load, meeting).is_none());
    }

    #[test]
    fn the_invited_people_are_asked_for_as_teams_does() {
        let meeting = &rooms_of(&listed())[0].target;
        let url = invited_url(meeting, &MeetingEvent::ICalUid("04/0+A=".into()));
        let end = "/beta/breakoutRoom/assignees/tenant/organizer/19_meeting_one%40thread.v2/0\
                   ?iCalUid=04%2F0%2BA%3D&userThreshold=300";
        assert!(url.ends_with(end), "{url}");
        let url = invited_url(meeting, &MeetingEvent::Id("AAMk=".into()));
        assert!(url.contains("?calendarEventId=AAMk%3D&"), "{url}");
        let invited = invited_of(&json!([
            {"email": "bo@example.com", "mri": "8:orgid:bo", "membership": ["Invitee"]},
            {"email": "ana@example.com", "membership": ["Invitee"]},
            {"mri": "8:orgid:no-address", "membership": ["ChatMember"]},
        ]));
        let found: Vec<_> = invited
            .iter()
            .map(|person| (person.email.as_str(), person.mri.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                ("bo@example.com", Some("8:orgid:bo")),
                ("ana@example.com", None)
            ]
        );
        assert!(invited_of(&Value::Null).is_empty());
    }

    #[test]
    fn only_people_with_a_work_account_get_a_room() {
        assert!(can_get_room("8:orgid:bo"));
        for mri in [
            "8:live:bo",
            "8:guest:bo",
            "8:bo",
            "bo@example.com",
            "28:bot",
        ] {
            assert!(!can_get_room(mri), "{mri}");
        }
    }

    #[test]
    fn the_settings_survive_the_way_to_the_service_and_back() {
        let unset = RoomSettings::from_response(&json!({}));
        assert_eq!(unset, RoomSettings::default());
        let settings = RoomSettings {
            choose_own_room: true,
            return_to_main: true,
            move_automatically: false,
            minutes: 95,
            managers: json!([{"mri": "8:orgid:bo"}]),
        };
        let body = settings.body();
        assert_eq!(body["roomDuration"], "01:35:00");
        assert_eq!(RoomSettings::from_response(&body), settings);
    }

    #[test]
    fn managers_are_added_and_removed_one_by_one() {
        let person = |mri: &str| RoomPerson {
            mri: mri.to_owned(),
            upn: None,
        };
        let mut settings = RoomSettings::default();
        settings.clear_managers();
        assert!(settings.body().get("managers").is_none());
        settings = RoomSettings::from_response(
            &json!({"managers": [{"mri": "8:orgid:bo", "role": "Presenter"}]}),
        );
        settings.set_manager(&person("8:orgid:ana"), true);
        settings.set_manager(&person("8:orgid:ana"), true);
        assert_eq!(
            settings.body()["managers"],
            json!([
                {"mri": "8:orgid:bo", "role": "Presenter"},
                {"mri": "8:orgid:ana", "objectId": "ana"},
            ])
        );
        settings.set_manager(&person("8:orgid:bo"), false);
        assert_eq!(settings.managers(), [person("8:orgid:ana")]);
        settings.clear_managers();
        assert_eq!(settings.body()["managers"], json!([]));
    }
}
