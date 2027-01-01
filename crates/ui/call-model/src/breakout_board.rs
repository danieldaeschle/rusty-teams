//! The breakout rooms of a meeting as its organizer and the managers of the rooms see them.

use std::hash::{BuildHasher as _, RandomState};

use calling::{BreakoutRoom, MeetingRooms, RoomPerson, RoomsRequest};

use crate::model::{CallKind, CallModel, TileState};
use calling::MeetingRole;

const BOT_PREFIX: &str = "28:";
const PHONE_PREFIX: &str = "4:";
/// Guests without an account cannot manage rooms.
const ACCOUNT_PREFIX: &str = "8:orgid:";

#[derive(Debug, Clone, Default)]
pub struct BreakoutBoard {
    pub loaded: Option<MeetingRooms>,
    pub running: Option<RoomsRequest>,
    pub failed: bool,
    /// The people who may manage the rooms beside the organizer.
    pub managers: Vec<String>,
    /// Who controls the rooms now. Only one person does at a time.
    pub controller: Option<String>,
    /// Somebody else had control, so the rooms have to be read again before they can change.
    pub outdated: bool,
    /// Threads of the open rooms. The list of the service calls an open room without people closed.
    open: Option<Vec<String>>,
}

impl BreakoutBoard {
    /// False while another request is on its way.
    pub fn start(&mut self, request: &RoomsRequest) -> bool {
        let is_load = *request == RoomsRequest::Load;
        if self.running.is_some() || self.outdated && !is_load {
            return false;
        }
        self.outdated = false;
        self.running = Some(request.clone());
        self.failed = false;
        true
    }

    pub fn settle(&mut self, result: Result<MeetingRooms, String>) {
        let request = self.running.take();
        let Ok(rooms) = result else {
            self.failed = true;
            return;
        };
        match request {
            Some(RoomsRequest::Open(opened)) => {
                let mut open = self.open_threads(&rooms);
                open.extend(opened.into_iter().map(|room| room.thread_id));
                self.open = Some(open);
            }
            Some(RoomsRequest::Close(closed)) => {
                let mut open = self.open_threads(&rooms);
                open.retain(|thread| closed.iter().all(|room| room.thread_id != *thread));
                self.open = Some(open);
            }
            Some(RoomsRequest::DeleteAll) => self.open = None,
            _ => {}
        }
        // Asked for before the control changed hands.
        if !self.outdated {
            self.loaded = Some(rooms);
        }
    }

    pub fn outdate(&mut self) {
        self.outdated = true;
        self.loaded = None;
    }

    fn open_threads(&self, rooms: &MeetingRooms) -> Vec<String> {
        self.open.clone().unwrap_or_else(|| {
            let open = rooms.rooms.iter().filter(|room| room.open);
            open.map(|room| room.target.thread_id.clone()).collect()
        })
    }

    pub fn set_open(&mut self, threads: Vec<String>) {
        self.open = Some(threads);
    }

    pub fn is_open(&self, room: &BreakoutRoom) -> bool {
        match &self.open {
            Some(open) => open.contains(&room.target.thread_id),
            None => room.open,
        }
    }

    pub fn rooms(&self) -> &[BreakoutRoom] {
        self.loaded.as_ref().map_or(&[], |loaded| &loaded.rooms)
    }

    pub fn open_rooms(&self) -> Vec<&BreakoutRoom> {
        let rooms = self.rooms().iter();
        rooms.filter(|room| self.is_open(room)).collect()
    }

    /// The rooms that change when a person goes to the room with this thread, or to none.
    pub fn moved(&self, person: &RoomPerson, to: Option<&str>) -> Vec<BreakoutRoom> {
        let mut changed = Vec::new();
        for room in self.rooms() {
            let inside = room.people.iter().any(|other| other.mri == person.mri);
            let wanted = to == Some(room.target.thread_id.as_str());
            if inside == wanted {
                continue;
            }
            let mut room = room.clone();
            if wanted {
                room.people.push(person.clone());
            } else {
                room.people.retain(|other| other.mri != person.mri);
            }
            changed.push(room);
        }
        changed
    }

    /// `is_here` is for people you cannot move: they stay in their room as long as they are here.
    pub fn shuffled(
        &self,
        people: Vec<RoomPerson>,
        is_here: impl Fn(&str) -> bool,
    ) -> Vec<BreakoutRoom> {
        let moves: Vec<String> = people.iter().map(|person| person.mri.clone()).collect();
        let groups = random_groups(people, self.rooms().len());
        let rooms = self.rooms().iter().cloned().zip(groups);
        rooms
            .map(|(mut room, people)| {
                room.people
                    .retain(|person| is_here(&person.mri) && !moves.contains(&person.mri));
                room.people.extend(people);
                room
            })
            .collect()
    }
}

impl CallModel {
    pub fn may_manage_rooms(&self) -> bool {
        let manages =
            (self.own_mri.as_ref()).is_some_and(|own| self.breakout_board.managers.contains(own));
        self.organizes_meeting()
            || self.kind == CallKind::Meeting
                && manages
                && self.own_role != Some(MeetingRole::Attendee)
    }

    /// The organizer needs no control as long as nobody else took it.
    pub fn controls_rooms(&self) -> bool {
        match &self.breakout_board.controller {
            Some(controller) => self.own_mri.as_ref() == Some(controller),
            None => self.organizes_meeting(),
        }
    }

    /// The presenters the organizer can choose, and the managers who are not here now.
    pub fn manager_choices(&self, managers: &[RoomPerson]) -> Vec<(RoomPerson, Option<String>)> {
        let presents = |role| matches!(role, Some(MeetingRole::Presenter | MeetingRole::Organizer));
        let is_manager = |mri: &str| managers.iter().any(|manager| manager.mri == mri);
        let mut choices: Vec<_> = self
            .tiles
            .iter()
            .filter(|tile| tile.state == TileState::Present && tile.mri.starts_with(ACCOUNT_PREFIX))
            .filter(|tile| presents(tile.role) || is_manager(&tile.mri))
            .map(|tile| {
                let person = RoomPerson {
                    mri: tile.mri.clone(),
                    upn: None,
                };
                (person, Some(tile.name.clone()))
            })
            .collect();
        for manager in managers {
            if !choices.iter().any(|(person, _)| person.mri == manager.mri) {
                let left = self.tiles.iter().find(|tile| tile.mri == manager.mri);
                let name = left.map(|tile| tile.name.clone());
                choices.push((manager.clone(), name.or_else(|| manager.upn.clone())));
            }
        }
        choices
    }
}

/// People who can be sent to a room: not bots, not phones, not yourself, and for a manager not
/// the organizer.
pub fn assignable(model: &CallModel) -> Vec<(RoomPerson, String)> {
    if model.kind != CallKind::Meeting {
        return Vec::new();
    }
    let present = model.tiles.iter().filter(|tile| {
        tile.state == TileState::Present
            && !tile.mri.starts_with(BOT_PREFIX)
            && !tile.mri.starts_with(PHONE_PREFIX)
            && (model.organizes_meeting() || tile.role != Some(MeetingRole::Organizer))
    });
    let person = |mri: &String| RoomPerson {
        mri: mri.clone(),
        upn: None,
    };
    present
        .map(|tile| (person(&tile.mri), tile.name.clone()))
        .collect()
}

pub fn random_groups(mut people: Vec<RoomPerson>, rooms: usize) -> Vec<Vec<RoomPerson>> {
    let order = RandomState::new();
    people.sort_by_key(|person| order.hash_one(&person.mri));
    let mut groups = vec![Vec::new(); rooms];
    for (index, person) in people.into_iter().enumerate() {
        if let Some(group) = groups.get_mut(index % rooms.max(1)) {
            group.push(person);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use calling::MeetingTarget;

    use super::*;

    fn person(name: &str) -> RoomPerson {
        RoomPerson {
            mri: format!("8:orgid:{name}"),
            upn: None,
        }
    }

    fn room(name: &str, thread: &str) -> BreakoutRoom {
        let target = MeetingTarget {
            thread_id: thread.to_owned(),
            message_id: None,
            tenant_id: "tenant".into(),
            organizer_id: "organizer".into(),
            meeting_data: None,
        };
        BreakoutRoom::new(name.to_owned(), target)
    }

    fn board() -> BreakoutBoard {
        let mut one = room("Room 1", "19:one@thread.v2");
        one.people = vec![person("bo")];
        let two = room("Room 2", "19:two@thread.v2");
        let mut board = BreakoutBoard::default();
        board.settle(Ok(MeetingRooms {
            rooms: vec![one, two],
            ..MeetingRooms::default()
        }));
        board
    }

    #[test]
    fn one_request_runs_at_a_time_and_a_failure_keeps_the_rooms() {
        let mut board = board();
        assert!(board.start(&RoomsRequest::Load));
        assert!(!board.start(&RoomsRequest::DeleteAll));
        board.settle(Err("HTTP 500".into()));
        assert!(board.failed);
        assert_eq!(board.rooms().len(), 2);
        assert!(board.start(&RoomsRequest::Load));
        assert!(!board.failed);
    }

    #[test]
    fn an_opened_room_without_people_is_open_until_it_closes() {
        let mut board = board();
        let loaded = board.loaded.clone().unwrap();
        let empty = vec![loaded.rooms[1].target.clone()];
        board.start(&RoomsRequest::Open(empty.clone()));
        board.settle(Ok(loaded.clone()));
        assert_eq!(board.open_rooms().len(), 1);
        assert!(board.is_open(&loaded.rooms[1]));
        board.start(&RoomsRequest::Close(empty));
        board.settle(Ok(loaded.clone()));
        assert!(board.open_rooms().is_empty());
        board.set_open(vec![loaded.rooms[0].target.thread_id.clone()]);
        assert!(board.is_open(&loaded.rooms[0]));
    }

    #[test]
    fn rooms_from_before_a_change_of_control_are_not_used() {
        let mut board = board();
        let old = board.loaded.clone().unwrap();
        assert!(board.start(&RoomsRequest::Load));
        board.outdate();
        board.settle(Ok(old.clone()));
        assert!(board.loaded.is_none());
        assert!(!board.start(&RoomsRequest::DeleteAll));
        assert!(board.start(&RoomsRequest::Load));
        board.settle(Ok(old));
        assert_eq!(board.rooms().len(), 2);
    }

    #[test]
    fn a_shuffle_keeps_people_who_cannot_be_moved_in_their_room() {
        let shuffled = board().shuffled(vec![person("ana")], |mri| mri == "8:orgid:bo");
        assert!(shuffled[0].people.contains(&person("bo")));
        let ana = shuffled.iter().flat_map(|room| &room.people);
        assert_eq!(ana.filter(|other| **other == person("ana")).count(), 1);
    }

    #[test]
    fn a_person_is_in_one_room_only() {
        let board = board();
        let changed = board.moved(&person("bo"), Some("19:two@thread.v2"));
        assert_eq!(changed.len(), 2);
        assert!(changed[0].people.is_empty());
        assert_eq!(changed[1].people, [person("bo")]);
        assert!(
            board
                .moved(&person("bo"), Some("19:one@thread.v2"))
                .is_empty()
        );
        assert_eq!(board.moved(&person("bo"), None).len(), 1);
    }

    #[test]
    fn a_shuffle_spreads_everybody_evenly() {
        let people: Vec<RoomPerson> = ["a", "b", "c", "d", "e"].map(person).into();
        let rooms = board().shuffled(people.clone(), |_| false);
        let mut sizes: Vec<usize> = rooms.iter().map(|room| room.people.len()).collect();
        sizes.sort_unstable();
        assert_eq!(sizes, [2, 3]);
        let everybody = rooms.iter().flat_map(|room| &room.people);
        assert_eq!(everybody.count(), people.len());
        assert!(random_groups(people, 0).is_empty());
    }
}
