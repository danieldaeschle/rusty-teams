//! Together mode: a bot of Teams joins the meeting and sends one picture with everybody in a
//! shared scene, and a wide one for beside shared content. The scene is chosen over the data channel,
//! which also says who sits where.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use serde_json::{Value, json};

pub const TOGETHER_BOT_MRI: &str = "28:9cd07db6-fab5-438c-8e34-44117fac7650";
/// Stands for the bot's wide picture wherever pictures go by person.
pub const TOGETHER_PANORAMA: &str = "28:9cd07db6-fab5-438c-8e34-44117fac7650#panorama";
pub const TOGETHER_DATA_ID: u8 = 13;
pub(crate) const TOGETHER_STATE: &str = "togetherMode";
pub(crate) const PANORAMA_LABEL: &str = "panoramic-video";
const SCENE_FILE_SUFFIX: &str = ".json";
const SCENE_CHOSEN: i64 = 200;
/// The bot already shows this scene.
const SCENE_UNCHANGED: i64 = 409;
/// Positions and sizes of the seats count up to this.
const SCENE_SIDE: f64 = 255.;
const FULL_SEATING: i64 = 0;
const SEATING_LIMIT: u64 = 1 << 20;
const ASK_AGAIN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TogetherNews {
    /// `by` is empty when the bot chose the scene itself.
    Scene {
        id: String,
        by: Option<String>,
    },
    SceneRefused,
}

pub fn parse_together_message(payload: &[u8]) -> Option<TogetherNews> {
    let message: Value = serde_json::from_slice(payload).ok()?;
    let content = &message["payload"];
    match message["eventType"].as_str()? {
        "sceneChanged" => Some(TogetherNews::Scene {
            id: content["sceneId"]
                .as_str()?
                .trim_end_matches(SCENE_FILE_SUFFIX)
                .to_owned(),
            by: content["userId"]
                .as_str()
                .filter(|user| !user.is_empty())
                .map(str::to_owned),
        }),
        "selectSceneResponse" => {
            let code = content["code"].as_i64()?;
            (code != SCENE_CHOSEN && code != SCENE_UNCHANGED).then_some(TogetherNews::SceneRefused)
        }
        _ => None,
    }
}

/// The scenes of Teams need no token; only a scene of an installed app does.
pub fn select_scene_message(scene_url: &str, message_id: u32) -> Value {
    json!({
        "eventType": "selectScene",
        "payload": {
            "sceneId": "",
            "messageId": message_id,
            "sceneUrl": scene_url,
            "skypeToken": "",
            "aadToken": null,
            "seating": null,
            "disableAutoFill": false,
        },
    })
}

pub fn seat_mapping_message() -> Value {
    json!({"eventType": "seatMapping", "payload": {}})
}

/// Where somebody sits, as shares of the picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Seat {
    pub mri: String,
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl Seat {
    fn parse(seat: &Value) -> Option<Self> {
        let share = |key: &str| Some((seat[key].as_f64()? / SCENE_SIDE) as f32);
        Some(Seat {
            mri: seat["mri"]
                .as_str()
                .filter(|mri| !mri.is_empty())?
                .to_owned(),
            left: share("x")?,
            top: share("y")?,
            width: share("w")?,
            height: share("h")?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seats {
    pub scene: Vec<Seat>,
    pub panorama: Vec<Seat>,
}

/// The ids under which the bot reports about its two pictures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Compositions {
    pub scene: Option<i64>,
    pub panorama: Option<i64>,
}

impl Compositions {
    pub(crate) fn parse(endpoints: &[&Value]) -> Self {
        let id_of = |label: &str| {
            endpoints
                .iter()
                .flat_map(|endpoint| {
                    endpoint["endpointMetadata"]["mediaCompositionBot"]["compositions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                })
                .find(|picture| {
                    picture["compositionType"] == "Audience" && picture["label"] == label
                })
                .and_then(|picture| picture["id"].as_i64())
        };
        Compositions {
            scene: id_of("main-video"),
            panorama: id_of(PANORAMA_LABEL),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SeatChange {
    None,
    Changed,
    /// An update in between is missing: only the whole plan helps.
    Missed,
}

#[derive(Debug, Default)]
struct SeatedPicture {
    last_update: u64,
    seats: BTreeMap<u64, Seat>,
}

/// Who sits where, kept from the updates of the bot.
#[derive(Debug, Default)]
pub struct SeatPlan {
    pictures: HashMap<Option<i64>, SeatedPicture>,
    asked: Option<Instant>,
}

impl SeatPlan {
    pub fn read(&mut self, payload: &[u8]) -> SeatChange {
        self.follow(payload).unwrap_or(SeatChange::None)
    }

    fn follow(&mut self, payload: &[u8]) -> Option<SeatChange> {
        let message: Value = serde_json::from_slice(payload).ok()?;
        let whole = match message["eventType"].as_str()? {
            "sceneChanged" => true,
            "seatingChanged" => false,
            _ => return None,
        };
        let content = &message["payload"];
        let update = number(&content["seqId"])?;
        let picture = self.pictures.entry(content["id"].as_i64()).or_default();
        if update <= picture.last_update {
            return None;
        }
        let plan = unpacked(content["seating"].as_str().unwrap_or_default());
        if whole && plan.is_none() {
            picture.seats.clear();
            return Some(SeatChange::Missed);
        }
        let plan = plan?;
        let seats = plan["seating"].as_array();
        let new_seats = seats
            .into_iter()
            .flatten()
            .filter_map(|seat| Some((number(&seat["id"])?, Seat::parse(seat)?)));
        if whole || plan["updateType"] == FULL_SEATING {
            if seats.is_some() {
                picture.seats = new_seats.collect();
            }
        } else if update > picture.last_update + 1 {
            return Some(SeatChange::Missed);
        } else {
            let freed = plan["freedSeats"].as_array().into_iter().flatten();
            let given = seats.into_iter().flatten().map(|seat| &seat["id"]);
            for seat in freed.chain(given).filter_map(number) {
                picture.seats.remove(&seat);
            }
            for (id, seat) in new_seats {
                picture.seats.retain(|_, old| old.mri != seat.mri);
                picture.seats.insert(id, seat);
            }
        }
        picture.last_update = update;
        Some(SeatChange::Changed)
    }

    pub fn seats(&self, compositions: Compositions) -> Seats {
        let of = |id: Option<i64>| {
            let picture = self.pictures.get(&id)?;
            Some(picture.seats.values().cloned().collect())
        };
        Seats {
            scene: of(compositions.scene).unwrap_or_default(),
            panorama: (compositions.panorama)
                .and_then(|id| of(Some(id)))
                .unwrap_or_default(),
        }
    }

    /// Whether to ask the bot for the whole plan now.
    pub fn may_ask(&self, now: Instant) -> bool {
        (self.asked).is_none_or(|asked| now.duration_since(asked) >= ASK_AGAIN)
    }

    pub fn note_asked(&mut self, now: Instant) {
        self.asked = Some(now);
    }

    pub fn is_empty(&self) -> bool {
        self.pictures
            .values()
            .all(|picture| picture.seats.is_empty())
    }
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn unpacked(text: &str) -> Option<Value> {
    let packed = STANDARD.decode(text).ok()?;
    let mut plan = Vec::new();
    let mut reader = GzDecoder::new(packed.as_slice()).take(SEATING_LIMIT);
    reader.read_to_end(&mut plan).ok()?;
    serde_json::from_slice(&plan).ok()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    fn packed(plan: Value) -> String {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(plan.to_string().as_bytes()).unwrap();
        STANDARD.encode(encoder.finish().unwrap())
    }

    fn seat(id: i64, mri: &str) -> Value {
        json!({"id": id, "mri": mri, "msi": 201, "x": 51, "y": 0, "w": 102, "h": 255})
    }

    fn update(event: &str, id: i64, number: Value, plan: Value) -> Vec<u8> {
        let payload = json!({"id": id, "seqId": number, "seating": packed(plan)});
        let message = json!({"eventType": event, "payload": payload});
        message.to_string().into_bytes()
    }

    const PICTURES: Compositions = Compositions {
        scene: Some(7),
        panorama: Some(8),
    };

    fn names(seats: &[Seat]) -> Vec<&str> {
        seats.iter().map(|seat| seat.mri.as_str()).collect()
    }

    #[test]
    fn the_seats_follow_the_updates_of_the_bot() {
        let mut plan = SeatPlan::default();
        let full = json!({"updateType": 0, "seating": [seat(1, "8:a"), seat(2, "8:b")]});
        let first = update("seatingChanged", 7, json!("4"), full);
        assert_eq!(plan.read(&first), SeatChange::Changed);
        assert_eq!(plan.read(&first), SeatChange::None, "an old one");
        let seats = plan.seats(PICTURES);
        assert_eq!(names(&seats.scene), ["8:a", "8:b"]);
        assert!(seats.panorama.is_empty());
        let shares = |seat: &Seat| [seat.left, seat.top, seat.width, seat.height];
        assert_eq!(shares(&seats.scene[0]), [0.2, 0., 0.4, 1.]);

        let moved = json!({"updateType": 1, "seating": [seat(3, "8:a")], "freedSeats": [2]});
        let moved = update("seatingChanged", 7, json!(5), moved);
        assert_eq!(plan.read(&moved), SeatChange::Changed);
        assert_eq!(names(&plan.seats(PICTURES).scene), ["8:a"]);

        let later = json!({"updateType": 1, "seating": [seat(4, "8:c")]});
        let later = update("seatingChanged", 7, json!(7), later);
        assert_eq!(plan.read(&later), SeatChange::Missed);
        assert_eq!(names(&plan.seats(PICTURES).scene), ["8:a"]);
    }

    #[test]
    fn a_new_scene_and_the_wide_picture_bring_their_own_seats() {
        let mut plan = SeatPlan::default();
        for (id, seat) in [(7, seat(1, "8:a")), (8, seat(1, "8:b"))] {
            let scene = update("sceneChanged", id, json!(1), json!({"seating": [seat]}));
            assert_eq!(plan.read(&scene), SeatChange::Changed);
        }
        let seats = plan.seats(PICTURES);
        assert_eq!(names(&seats.scene), ["8:a"]);
        assert_eq!(names(&seats.panorama), ["8:b"]);
        assert!(!plan.is_empty());

        let other = json!({"eventType": "sceneChanged", "payload": {"id": 7, "seqId": 2}});
        assert_eq!(plan.read(other.to_string().as_bytes()), SeatChange::Missed);
        assert!(plan.seats(PICTURES).scene.is_empty());
        let answer = json!({"updateType": 0, "seating": [seat(1, "8:c")]});
        let answer = update("seatingChanged", 7, json!(2), answer);
        assert_eq!(plan.read(&answer), SeatChange::Changed);
        assert_eq!(names(&plan.seats(PICTURES).scene), ["8:c"]);
    }

    #[test]
    fn the_whole_plan_is_asked_for_once_in_a_while() {
        let (mut plan, now) = (SeatPlan::default(), Instant::now());
        assert!(plan.may_ask(now));
        plan.note_asked(now);
        assert!(!plan.may_ask(now + ASK_AGAIN / 2));
        assert!(plan.may_ask(now + ASK_AGAIN));
        for broken in ["", "no base64", "bm8gZ3ppcA=="] {
            let payload = json!({"id": 7, "seqId": 1, "seating": broken});
            let message = json!({"eventType": "seatingChanged", "payload": payload});
            assert_eq!(plan.read(message.to_string().as_bytes()), SeatChange::None);
        }
    }

    fn parse(message: Value) -> Option<TogetherNews> {
        parse_together_message(message.to_string().as_bytes())
    }

    #[test]
    fn the_bot_tells_its_scene_and_who_chose_it() {
        let scene = |user: Value| {
            json!({"eventType": "sceneChanged", "payload": {
                "id": 1982924248, "userId": user, "sceneId": "b28edfb7.json",
                "seating": "", "seqId": 1, "sceneType": "default"
            }})
        };
        assert_eq!(
            parse(scene(Value::Null)),
            Some(TogetherNews::Scene {
                id: "b28edfb7".into(),
                by: None
            })
        );
        assert_eq!(
            parse(scene(json!("8:orgid:ana"))),
            Some(TogetherNews::Scene {
                id: "b28edfb7".into(),
                by: Some("8:orgid:ana".into())
            })
        );
    }

    #[test]
    fn only_a_refused_scene_is_news() {
        let answer = |code: i64| json!({"eventType": "selectSceneResponse", "payload": {"messageId": 1, "code": code}});
        assert_eq!(parse(answer(200)), None);
        assert_eq!(parse(answer(409)), None);
        assert_eq!(parse(answer(403)), Some(TogetherNews::SceneRefused));
        assert_eq!(parse(json!({"eventType": "seatingChanged"})), None);
        assert_eq!(parse_together_message(b"no json"), None);
    }
}
