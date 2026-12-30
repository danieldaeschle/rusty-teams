//! Rooms for a new meeting: the organization's list and who of them is free at its time.

use std::collections::HashMap;

use calling::nearby_rooms::NearbyRoom;
use chatsvc::PersonSchedule;
use chrono::{DateTime, Duration, Utc};
use futures_util::future::join_all;
use graph::MeetingRoom;
use tokio::sync::oneshot;

use crate::app_state::AppState;
use crate::runtime;

/// Rooms one `getSchedule` request asks for; Graph accepts at most 20.
pub const SCHEDULE_CHUNK: usize = 20;

const SHORTEST_WINDOW_MINUTES: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomList {
    Loading,
    Loaded(Vec<MeetingRoom>),
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomStatus {
    Available,
    Unavailable,
}

/// Status by lowercase address. A room whose calendar cannot be read has none.
pub type RoomStatuses = HashMap<String, RoomStatus>;

/// `getSchedule` also returns entries that only touch the window, and tentative ones block a
/// room as busy ones do.
fn statuses(
    schedules: &[PersonSchedule],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> RoomStatuses {
    schedules
        .iter()
        .filter(|schedule| schedule.error.is_none())
        .map(|schedule| {
            let taken = schedule
                .busy
                .iter()
                .any(|busy| busy.start < end && busy.end > start);
            let status = if taken {
                RoomStatus::Unavailable
            } else {
                RoomStatus::Available
            };
            (schedule.email.to_lowercase(), status)
        })
        .collect()
}

/// Rooms to offer before anything is typed: free ones first, and of those the ones that seat
/// everybody. A room of unknown size counts as big enough. Otherwise the order of the list stays.
pub fn suggested_rooms(
    rooms: &[MeetingRoom],
    statuses: &RoomStatuses,
    people: usize,
    limit: usize,
) -> Vec<MeetingRoom> {
    let mut ranked: Vec<&MeetingRoom> = rooms.iter().collect();
    ranked.sort_by_key(|room| {
        let status = match statuses.get(&room.address.to_lowercase()) {
            Some(RoomStatus::Available) => 0,
            None => 1,
            Some(RoomStatus::Unavailable) => 2,
        };
        let too_small = room
            .capacity
            .is_some_and(|capacity| (capacity as usize) < people);
        (status, too_small)
    });
    ranked.into_iter().take(limit).cloned().collect()
}

/// Rooms shown in the pre-join "Room audio" picker: filtered by query (matching name, address,
/// or building) and ordered with exact/prefix name matches first when searching, then available
/// rooms before unknown availability and unavailable rooms.
pub fn filter_prejoin_rooms(
    rooms: &[MeetingRoom],
    statuses: &RoomStatuses,
    query: &str,
) -> Vec<MeetingRoom> {
    let needle = query.trim().to_lowercase();
    let mut matched: Vec<&MeetingRoom> = rooms
        .iter()
        .filter(|room| {
            needle.is_empty()
                || room.name.to_lowercase().contains(&needle)
                || room.address.to_lowercase().contains(&needle)
                || room
                    .building
                    .as_deref()
                    .is_some_and(|building| building.to_lowercase().contains(&needle))
        })
        .collect();
    matched.sort_by_cached_key(|room| {
        let name_rank = if needle.is_empty() {
            0
        } else {
            let lower_name = room.name.to_lowercase();
            if lower_name == needle {
                0
            } else if lower_name.starts_with(&needle) {
                1
            } else if lower_name.contains(&needle) {
                2
            } else {
                3
            }
        };
        let status_rank = match statuses.get(&room.address.to_lowercase()) {
            Some(RoomStatus::Available) => 0,
            None => 1,
            Some(RoomStatus::Unavailable) => 2,
        };
        (name_rank, status_rank)
    });
    matched.into_iter().cloned().collect()
}

/// Two rooms of the demo organization that are heard close by.
pub fn demo_nearby_rooms() -> Vec<(NearbyRoom, MeetingRoom)> {
    (crate::demo::meeting_rooms().into_iter())
        .skip(1)
        .step_by(2)
        .take(2)
        .map(|room| {
            let heard = NearbyRoom {
                user_id: format!("demo-nearby-{}", room.name.to_lowercase()),
                code: Some(1),
                signal: -60,
                beside: false,
            };
            (heard, room)
        })
        .collect()
}

impl AppState {
    pub fn meeting_rooms(&self) -> oneshot::Receiver<Result<Vec<MeetingRoom>, String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(Ok(crate::demo::meeting_rooms()));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(Err(app_base::ui_locale::tr("calls.notice.not_connected")));
            return receiver;
        };
        runtime::spawn(async move {
            let _ = sender.send(launcher.meeting_rooms().await);
        });
        receiver
    }

    pub fn room_user_id(&self, address: String) -> oneshot::Receiver<Option<String>> {
        let (sender, receiver) = oneshot::channel();
        let trimmed = address.trim();
        let valid_address = trimmed.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !trimmed.chars().any(char::is_whitespace)
        });
        if !valid_address {
            let _ = sender.send(None);
            return receiver;
        }
        if self.mode.demo {
            let slug: String = trimmed
                .chars()
                .map(|character| {
                    if character.is_ascii_alphanumeric() {
                        character.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            let _ = sender.send(Some(format!("demo-room-{slug}")));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            let _ = sender.send(None);
            return receiver;
        };
        let address = trimmed.to_owned();
        let log = self.diagnostics.clone();
        runtime::spawn(async move {
            let resolved = match launcher.room_user_id(&address).await {
                Ok(Some(id)) => Some(id),
                Ok(None) => {
                    log.record("rooms: user id not found in directory");
                    None
                }
                Err(_) => {
                    log.record("rooms: user id lookup failed");
                    None
                }
            };
            let _ = sender.send(resolved);
        });
        receiver
    }

    /// The room of a device that was heard close by. None for a room of another organization.
    pub fn room_of(&self, user_id: String) -> oneshot::Receiver<Option<MeetingRoom>> {
        let (sender, receiver) = oneshot::channel();
        if let Some(launcher) = self.call_launcher.clone().filter(|_| !self.mode.demo) {
            runtime::spawn(async move {
                let _ = sender.send(launcher.room_of(&user_id).await);
            });
        }
        receiver
    }

    /// Which of the rooms are free from `start` to `end`. Rooms that could not be asked are
    /// missing in the answer.
    pub fn room_statuses(
        &self,
        addresses: Vec<String>,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> oneshot::Receiver<RoomStatuses> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            let _ = sender.send(statuses(
                &crate::demo::room_schedules(&addresses, start, end),
                start,
                end,
            ));
            return receiver;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return receiver;
        };
        // A meeting can be shorter than one slot of the answer. `statuses` looks at the real end.
        let asked_end = end.max(start + Duration::minutes(SHORTEST_WINDOW_MINUTES));
        let log = self.diagnostics.clone();
        runtime::spawn(async move {
            let answers = join_all(
                addresses
                    .chunks(SCHEDULE_CHUNK)
                    .map(|chunk| launcher.schedules(chunk, start, asked_end)),
            )
            .await;
            let mut all = RoomStatuses::new();
            for answer in answers {
                match answer {
                    Ok(schedules) => all.extend(statuses(&schedules, start, end)),
                    Err(_) => log.record("rooms: availability request failed"),
                }
            }
            let _ = sender.send(all);
        });
        receiver
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::BusyTime;
    use chrono::TimeZone as _;

    use super::*;

    fn room(name: &str, capacity: Option<u32>) -> MeetingRoom {
        MeetingRoom {
            name: name.into(),
            address: format!("{name}@example.com"),
            capacity,
            building: None,
        }
    }

    #[test]
    fn a_room_is_taken_only_by_an_entry_inside_the_window() {
        let start = Utc.with_ymd_and_hms(2026, 12, 26, 14, 0, 0).unwrap();
        let end = start + Duration::minutes(30);
        let schedule = |email: &str, offset: i64, error: Option<&str>| PersonSchedule {
            email: email.into(),
            items: Vec::new(),
            busy: vec![BusyTime {
                start: start + Duration::minutes(offset),
                end: end + Duration::minutes(offset),
                status: "tentative".into(),
            }],
            error: error.map(str::to_owned),
        };
        let found = statuses(
            &[
                schedule("Before@example.com", -30, None),
                schedule("after@example.com", 30, None),
                schedule("overlap@example.com", 15, None),
                schedule("hidden@example.com", 0, Some("no access")),
            ],
            start,
            end,
        );
        assert_eq!(found["before@example.com"], RoomStatus::Available);
        assert_eq!(found["after@example.com"], RoomStatus::Available);
        assert_eq!(found["overlap@example.com"], RoomStatus::Unavailable);
        assert!(!found.contains_key("hidden@example.com"));
    }

    #[test]
    fn free_rooms_that_seat_everybody_are_suggested_first() {
        let rooms = [
            room("taken", Some(9)),
            room("small", Some(2)),
            room("unread", Some(9)),
            room("fits", Some(4)),
            room("unsized", None),
        ];
        let found = RoomStatuses::from([
            ("taken@example.com".into(), RoomStatus::Unavailable),
            ("small@example.com".into(), RoomStatus::Available),
            ("fits@example.com".into(), RoomStatus::Available),
            ("unsized@example.com".into(), RoomStatus::Available),
        ]);
        let names: Vec<String> = suggested_rooms(&rooms, &found, 4, 4)
            .into_iter()
            .map(|room| room.name)
            .collect();
        assert_eq!(names, ["fits", "unsized", "small", "unread"]);
    }

    #[test]
    fn prejoin_room_filter_matches_name_address_or_building_with_available_first() {
        let mut boardroom = room("Boardroom", Some(12));
        boardroom.building = Some("North Wing".into());
        let mut studio = room("Studio A", Some(6));
        studio.building = Some("North Wing".into());
        let mut huddle = room("Huddle", Some(4));
        huddle.building = Some("South Wing".into());
        let rooms = [boardroom, studio, huddle];
        let found = RoomStatuses::from([
            ("boardroom@example.com".into(), RoomStatus::Unavailable),
            ("studio a@example.com".into(), RoomStatus::Available),
        ]);

        let all_names: Vec<String> = filter_prejoin_rooms(&rooms, &found, "")
            .into_iter()
            .map(|room| room.name)
            .collect();
        assert_eq!(all_names, ["Studio A", "Huddle", "Boardroom"]);

        let north_names: Vec<String> = filter_prejoin_rooms(&rooms, &found, "north")
            .into_iter()
            .map(|room| room.name)
            .collect();
        assert_eq!(north_names, ["Studio A", "Boardroom"]);
    }
}
