use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use app_ui_kit::spoken::{read_heading, read_text};
use calling::nearby_rooms::{ENDS_WITHOUT_BLUETOOTH, NearbyNews, NearbyRoom, NearbyRooms, scan};
use futures_util::future::{Either, select};
use gpui_kit::*;

use super::prejoin_view::PrejoinView;
use crate::call::{AudioChoice, MeetingRoom};
use crate::i18n::tr;
use crate::theme;

const FORGET_PERIOD: Duration = Duration::from_secs(5);
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(30);

/// The rooms close by, listened for while room audio is chosen.
#[derive(Default)]
pub(super) struct Nearby {
    heard: NearbyRooms,
    rooms: HashMap<String, MeetingRoom>,
    asked: HashMap<String, Instant>,
    /// Chosen by themselves once, so that taking one out counts.
    offered: HashSet<String>,
    bluetooth_off: bool,
    listening: Option<Task<()>>,
}

impl Nearby {
    fn listed(&self) -> impl Iterator<Item = (&NearbyRoom, &MeetingRoom)> {
        (self.heard.iter()).filter_map(|heard| Some((heard, self.rooms.get(&heard.user_id)?)))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.listed().next().is_none()
    }

    pub(super) fn rooms(&self) -> Vec<MeetingRoom> {
        self.listed().map(|(_, room)| room.clone()).collect()
    }

    pub(super) fn heard_as(&self, room: &MeetingRoom) -> Option<NearbyRoom> {
        self.listed()
            .find(|(_, listed)| listed.address.eq_ignore_ascii_case(&room.address))
            .map(|(heard, _)| heard.clone())
    }

    /// Whether to look up the name of a room now, again when the last time gave no answer.
    fn may_ask(&mut self, user_id: &str, now: Instant) -> bool {
        let asked = self.asked.get(user_id);
        if asked.is_some_and(|asked| now.saturating_duration_since(*asked) < ASK_AGAIN_AFTER) {
            return false;
        }
        self.asked.insert(user_id.to_owned(), now);
        true
    }

    fn take_beside(&mut self) -> Option<MeetingRoom> {
        let (user_id, room) = (self.listed())
            .find(|(heard, _)| heard.beside && !self.offered.contains(&heard.user_id))
            .map(|(heard, room)| (heard.user_id.clone(), room.clone()))?;
        self.offered.insert(user_id);
        Some(room)
    }

    pub(super) fn note(&self) -> Option<Stateful<Div>> {
        self.bluetooth_off.then(|| {
            read_text(
                "prejoin-bluetooth-off",
                tr("calls.prejoin.turn_on_bluetooth"),
            )
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
        })
    }
}

pub(super) fn list_heading(id: &'static str, text: String) -> impl IntoElement {
    read_heading(id, text)
        .flex_none()
        .px(px(8.))
        .pt(px(4.))
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
}

impl PrejoinView {
    /// Starts or stops listening, as the chosen audio needs it.
    pub(super) fn follow_nearby_rooms(&mut self, cx: &mut Context<Self>) {
        if self.options.audio != AudioChoice::RoomAudio {
            self.nearby = Nearby::default();
            return;
        }
        if self.nearby.listening.is_some() {
            return;
        }
        if self.demo {
            for (heard, room) in crate::call::rooms::demo_nearby_rooms() {
                self.nearby.rooms.insert(heard.user_id.clone(), room);
                self.nearby.heard.heard(heard, Instant::now());
            }
            return;
        }
        self.nearby.listening = Some(cx.spawn(async move |this, cx| {
            let mut running = scan();
            let mut off = false;
            let mut last_forget = Instant::now();
            loop {
                let pause = cx.background_executor().timer(FORGET_PERIOD);
                let (news, ended) = match select(Box::pin(running.news.recv()), pause).await {
                    Either::Left((Some(news), _)) => (news, false),
                    Either::Left((None, _)) => (NearbyNews::BluetoothOff, true),
                    Either::Right(_) if off && !ENDS_WITHOUT_BLUETOOTH => {
                        (NearbyNews::BluetoothOff, false)
                    }
                    Either::Right(_) => (NearbyNews::Listening, false),
                };
                off = news == NearbyNews::BluetoothOff;
                let forget = last_forget.elapsed() >= FORGET_PERIOD;
                if forget {
                    last_forget = Instant::now();
                }
                let shown = this.update(cx, |view, cx| {
                    let was_off = std::mem::replace(&mut view.nearby.bluetooth_off, off);
                    let forgot = forget && view.nearby.heard.forget_silent(Instant::now());
                    if was_off != off || forgot {
                        cx.notify();
                    }
                    if let NearbyNews::Room(room) = news {
                        view.hear_room(room, cx);
                    }
                });
                if shown.is_err() {
                    return;
                }
                if ended || (off && ENDS_WITHOUT_BLUETOOTH) {
                    cx.background_executor().timer(FORGET_PERIOD).await;
                    running = scan();
                }
            }
        }));
    }

    fn hear_room(&mut self, heard: NearbyRoom, cx: &mut Context<Self>) {
        let user_id = heard.user_id.clone();
        let is_new = self.nearby.heard.heard(heard, Instant::now());
        if self.nearby.rooms.contains_key(&user_id) {
            if is_new {
                cx.notify();
            }
            self.choose_room_beside(cx);
            return;
        }
        if !self.nearby.may_ask(&user_id, Instant::now()) {
            return;
        }
        let lookup = self.app.read(cx).room_of(user_id.clone());
        cx.spawn(async move |this, cx| {
            let Ok(Some(room)) = lookup.await else {
                return;
            };
            this.update(cx, |view, cx| {
                view.nearby.rooms.insert(user_id, room);
                view.choose_room_beside(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Teams takes the room you are in by itself, unless you are choosing one.
    fn choose_room_beside(&mut self, cx: &mut Context<Self>) {
        if self.options.room.is_some() || !self.room_search.read(cx).value().is_empty() {
            return;
        }
        if let Some(room) = self.nearby.take_beside() {
            self.pick_room(room, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use calling::nearby_rooms::NearbyRoom;

    use super::{ASK_AGAIN_AFTER, Nearby};
    use crate::call::MeetingRoom;

    fn hear(nearby: &mut Nearby, name: &str, signal: i16) {
        let heard = NearbyRoom {
            user_id: name.into(),
            code: Some(7),
            signal,
            beside: signal >= -50,
        };
        nearby.heard.heard(heard, Instant::now());
    }

    fn know(nearby: &mut Nearby, name: &str) -> MeetingRoom {
        let room = MeetingRoom {
            name: name.into(),
            address: format!("{name}@example.com"),
            ..Default::default()
        };
        nearby.rooms.insert(name.into(), room.clone());
        room
    }

    #[test]
    fn the_room_you_are_in_is_chosen_once() {
        let mut nearby = Nearby::default();
        hear(&mut nearby, "far", -70);
        hear(&mut nearby, "here", -45);
        assert_eq!(nearby.take_beside(), None, "its name is not known yet");
        know(&mut nearby, "far");
        let here = know(&mut nearby, "here");
        assert_eq!(nearby.rooms()[0], here);
        assert_eq!(nearby.take_beside(), Some(here));
        assert_eq!(nearby.take_beside(), None);
    }

    #[test]
    fn a_name_that_was_not_found_is_asked_for_again_later() {
        let mut nearby = Nearby::default();
        let start = Instant::now();
        assert!(nearby.may_ask("room", start));
        assert!(!nearby.may_ask("room", start + Duration::from_secs(1)));
        assert!(nearby.may_ask("other", start + Duration::from_secs(1)));
        assert!(nearby.may_ask("room", start + ASK_AGAIN_AFTER));
    }

    #[test]
    fn a_room_found_in_the_list_gets_the_code_of_the_one_close_by() {
        let mut nearby = Nearby::default();
        hear(&mut nearby, "Here", -60);
        let mut listed = know(&mut nearby, "Here");
        listed.address = listed.address.to_uppercase();
        assert_eq!(nearby.heard_as(&listed).unwrap().code, Some(7));
        listed.address = "other@example.com".into();
        assert_eq!(nearby.heard_as(&listed), None);
    }
}
