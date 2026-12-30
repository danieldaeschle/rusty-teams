use serde::Deserialize;
use session::Scope;

use crate::User;
use crate::client::Graph;
use crate::error::Result;
use crate::profile::parse_mail;
use crate::urls;

/// Lists capacity and building too, but many organizations do not grant it to Teams web.
const PLACES_SCOPE: &str = "Place.Read.All";
const FIND_ROOMS_SCOPE: &str = "User.ReadBasic.All";

/// A meeting room of the organization. It is booked by inviting its mailbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeetingRoom {
    pub name: String,
    pub address: String,
    pub capacity: Option<u32>,
    pub building: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Place {
    display_name: Option<String>,
    email_address: Option<String>,
    capacity: Option<u32>,
    building: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FoundRoom {
    name: Option<String>,
    address: Option<String>,
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn room(
    name: Option<String>,
    address: Option<String>,
    capacity: Option<u32>,
    building: Option<String>,
) -> Option<MeetingRoom> {
    let address = filled(address)?;
    Some(MeetingRoom {
        name: filled(name).unwrap_or_else(|| address.clone()),
        address,
        // Exchange reports 0 for a room without a capacity.
        capacity: capacity.filter(|capacity| *capacity > 0),
        building: filled(building),
    })
}

fn sorted(rooms: impl Iterator<Item = MeetingRoom>) -> Vec<MeetingRoom> {
    let mut rooms: Vec<MeetingRoom> = rooms.collect();
    rooms.sort_by_cached_key(|room| (room.name.to_lowercase(), room.address.to_lowercase()));
    rooms.dedup_by(|left, right| left.address.eq_ignore_ascii_case(&right.address));
    rooms
}

fn from_places(places: Vec<Place>) -> Vec<MeetingRoom> {
    sorted(places.into_iter().filter_map(|place| {
        room(
            place.display_name,
            place.email_address,
            place.capacity,
            place.building,
        )
    }))
}

fn from_found(found: Vec<FoundRoom>) -> Vec<MeetingRoom> {
    sorted(
        found
            .into_iter()
            .filter_map(|found| room(found.name, found.address, None, None)),
    )
}

/// Places know more about a room, so they win when they answer with any.
fn pick(
    places: Result<Vec<MeetingRoom>>,
    found: Result<Vec<MeetingRoom>>,
) -> Result<Vec<MeetingRoom>> {
    match (places, found) {
        (Ok(places), _) if !places.is_empty() => Ok(places),
        (Ok(places), Err(_)) => Ok(places),
        (_, found) => found,
    }
}

fn is_valid_room_address(address: &str) -> bool {
    let trimmed = address.trim();
    trimmed.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && !domain.is_empty() && !trimmed.chars().any(char::is_whitespace)
    })
}

fn pick_room_user_id(users: &[User], address: &str) -> Option<String> {
    let address = address.trim();
    let upn_match = users.iter().find(|user| {
        !user.id.trim().is_empty()
            && user
                .user_principal_name
                .as_deref()
                .is_some_and(|upn| upn.trim().eq_ignore_ascii_case(address))
    });
    let mail_match = upn_match.or_else(|| {
        users.iter().find(|user| {
            !user.id.trim().is_empty()
                && user
                    .mail
                    .as_deref()
                    .is_some_and(|mail| mail.trim().eq_ignore_ascii_case(address))
        })
    });
    mail_match.map(|user| user.id.trim().to_owned())
}

impl Graph {
    /// The rooms of the organization, by name. Both lists are asked at once: which of them the
    /// account may read is only known from the answer.
    pub async fn meeting_rooms(&self) -> Result<Vec<MeetingRoom>> {
        let (places, found) = (urls::places_rooms(), urls::find_rooms());
        let (places, found) = tokio::join!(
            self.get_all::<Place>(&places, Scope::graph(PLACES_SCOPE)),
            self.get_all::<FoundRoom>(&found, Scope::graph(FIND_ROOMS_SCOPE)),
        );
        pick(places.map(from_places), found.map(from_found))
    }

    /// The room behind an account.
    pub async fn room_of(&self, user_id: &str) -> Result<Option<MeetingRoom>> {
        let user = self
            .get(&urls::user_mail(user_id), &Scope::graph(FIND_ROOMS_SCOPE))
            .await?;
        let name = user["displayName"].as_str().map(str::to_owned);
        Ok(room(name, parse_mail(&user), None, None))
    }

    /// Resolves a room's mailbox address to its directory object id so calling can invite
    /// `8:orgid:<id>` when joining a meeting with room audio.
    pub async fn room_user_id(&self, address: &str) -> Result<Option<String>> {
        let address = address.trim();
        if !is_valid_room_address(address) {
            return Ok(None);
        }
        let users = self.search_people(address).await?;
        Ok(pick_room_user_id(&users, address))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::Error;

    fn refused() -> Error {
        session::Error::api(403, "places", json!({})).into()
    }

    #[test]
    fn places_give_capacity_and_building_and_skip_rooms_without_a_mailbox() {
        let places = serde_json::from_value(json!([
            {"displayName": "Room 2", "emailAddress": "room2@example.com", "capacity": 0, "building": " "},
            {"displayName": "room 1", "emailAddress": "room1@example.com", "capacity": 7, "building": "North"},
            {"displayName": "No mailbox", "emailAddress": null, "capacity": 4}
        ]))
        .unwrap();
        assert_eq!(
            from_places(places),
            [
                MeetingRoom {
                    name: "room 1".into(),
                    address: "room1@example.com".into(),
                    capacity: Some(7),
                    building: Some("North".into()),
                },
                MeetingRoom {
                    name: "Room 2".into(),
                    address: "room2@example.com".into(),
                    capacity: None,
                    building: None,
                },
            ]
        );
    }

    #[test]
    fn find_rooms_answers_when_places_are_refused_or_empty() {
        let found = || {
            from_found(
                serde_json::from_value(json!([{"name": "Room 1", "address": "room1@example.com"}]))
                    .unwrap(),
            )
        };
        assert_eq!(pick(Err(refused()), Ok(found())).unwrap(), found());
        assert_eq!(pick(Ok(Vec::new()), Ok(found())).unwrap(), found());
        assert!(pick(Ok(Vec::new()), Err(refused())).unwrap().is_empty());
        assert!(pick(Err(refused()), Err(refused())).is_err());
    }

    #[test]
    fn room_user_id_matches_address_and_prefers_upn() {
        let users: Vec<User> = serde_json::from_value(json!([
            {"id": "   ", "displayName": "Blank", "userPrincipalName": "boardroom@example.com"},
            {"id": "other-id", "displayName": "Unrelated", "mail": "other@example.com"},
            {"id": "mail-id", "displayName": "Contact", "mail": "Boardroom@Example.com"},
            {"id": " 11111111-2222-3333-4444-555555555555 ", "displayName": "Boardroom", "userPrincipalName": "boardroom@example.com"}
        ]))
        .unwrap();
        assert_eq!(
            pick_room_user_id(&users, "BOARDROOM@example.com"),
            Some("11111111-2222-3333-4444-555555555555".into())
        );
        assert_eq!(
            pick_room_user_id(&users[..3], "boardroom@example.com"),
            Some("mail-id".into())
        );
        assert_eq!(pick_room_user_id(&users, "missing@example.com"), None);
        assert!(is_valid_room_address("room@example.com"));
        assert!(!is_valid_room_address("@"));
        assert!(!is_valid_room_address("room@"));
        assert!(!is_valid_room_address("room @example.com"));
    }
}
