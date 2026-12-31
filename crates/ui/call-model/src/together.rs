//! Together mode: everybody in one scene, drawn by a bot of Teams that joins the meeting.

use calling::together::{Seats, TOGETHER_BOT_MRI};
use calling::{MeetingRole, RosterEntry};
use chatsvc::teams_cdn::{SCENE_BASE_URL, SCENE_PICTURE_BASE_URL};

use super::model::{CallKind, CallModel};

/// Teams offers it from here on; the organizer always may.
const PEOPLE_NEEDED: usize = 4;
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Together {
    /// This window shows it.
    pub shown: bool,
    pub bot_here: bool,
    /// How often the bot was called.
    pub tries: u32,
    pub scene: Option<String>,
    /// Who applied it for everyone.
    pub for_all: Option<String>,
    /// The bot sends the wide picture too.
    pub has_panorama: bool,
    pub seats: Seats,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Scene {
    pub id: &'static str,
    pub name: &'static str,
    folder: &'static str,
    picture: &'static str,
}

impl Scene {
    pub fn url(&self) -> String {
        format!(
            "{SCENE_BASE_URL}/{}/{}_file.json?v=1.0",
            self.folder, self.id
        )
    }

    pub fn picture_url(&self) -> String {
        format!("{SCENE_PICTURE_BASE_URL}/{}.png", self.picture)
    }
}

const fn scene(
    name: &'static str,
    folder: &'static str,
    picture: &'static str,
    id: &'static str,
) -> Scene {
    Scene {
        id,
        name,
        folder,
        picture,
    }
}

/// `togethermodescenes/scenes.json` of Teams, without the two scenes that have no file.
pub const SCENES: [Scene; 13] = [
    scene(
        "Auditorium",
        "Auditorium",
        "default-new-thumbnail",
        "b28edfb7-e716-4620-9476-65a925dfbbe0",
    ),
    scene(
        "Auditorium Dark",
        "Auditorium-Dark",
        "AudiDark-Thumb",
        "1b33102b-f802-44e1-bcd8-13132230c092",
    ),
    scene(
        "Amphitheater",
        "Amphitheater",
        "Amphitheater-Thumb",
        "8a94e387-f5e5-409b-b270-378a493e95ff",
    ),
    scene(
        "Conference Room",
        "Conference-Room",
        "Conf-Thumb",
        "ffdfb2d4-f9d0-4df5-a89b-39e05adb220f",
    ),
    scene(
        "Dining Room",
        "Dining-Room",
        "DiningRoom-Thumbnail",
        "117b352c-ca7f-48b1-9475-ec479e5d0b90",
    ),
    scene(
        "Classroom",
        "Classroom",
        "Classroom-Thumb",
        "adb904b0-40eb-430d-8247-08a3cebe64d3",
    ),
    scene(
        "Auditorium Gold",
        "Auditorium-Gold",
        "AudiGold-Thumb",
        "31545154-3b47-473f-a24e-b524d5f5fc14",
    ),
    scene(
        "Halo",
        "Halo",
        "Halo-Thumb",
        "96d4676c-1605-4a94-91ac-190fbe150a2e",
    ),
    scene(
        "Coffee Shop",
        "Coffee-Shop",
        "CoffeeShop-Thumb",
        "18fae0e2-09ec-436d-bf02-89d254d3f64f",
    ),
    scene(
        "Big Conference Room",
        "Big-Conference-Room",
        "BigConfRoom-Thumb",
        "b769de06-d86c-4805-917c-4475e6821985",
    ),
    scene(
        "Minecraft",
        "Minecraft",
        "Minecraft-Thumb",
        "4ee05d3e-509d-497e-a92c-9c1049dc930a",
    ),
    scene(
        "Underwater",
        "Underwater",
        "Underwater-Thumb",
        "2b77208c-0815-4e8a-84e3-de63e867d964",
    ),
    scene(
        "Abstract",
        "Abstract",
        "AbstractD-Thumb",
        "49be321b-7602-41eb-be9f-f14e83146448",
    ),
];

impl CallModel {
    pub fn offers_together(&self) -> bool {
        matches!(self.kind, CallKind::Meeting | CallKind::Group) && self.is_live() && !self.lobby
    }

    pub fn can_use_together(&self) -> bool {
        self.offers_together()
            && (self.together.shown
                || self.organizes_meeting()
                || self.present_others() + 1 >= PEOPLE_NEEDED)
    }

    /// The whole scene, in the place of the people.
    pub fn shows_together(&self) -> bool {
        self.together.shown && (!self.has_content() || self.content_aside)
    }

    /// Above shared content Teams shows a wide picture of the scene.
    pub fn shows_panorama(&self) -> bool {
        let together = &self.together;
        let comes = together.has_panorama || !together.bot_here;
        together.shown && comes && self.has_content() && !self.content_aside
    }

    /// While it applies to everyone only the organizer changes the scene.
    pub fn can_choose_scene(&self) -> bool {
        let presents = self.can_manage() || self.own_role == Some(MeetingRole::Presenter);
        self.together.shown
            && self.together.bot_here
            && self.kind == CallKind::Meeting
            && match self.together.for_all {
                Some(_) => self.can_manage(),
                None => presents,
            }
    }

    pub fn can_apply_together_for_all(&self) -> bool {
        self.organizes_meeting() && self.together.shown && self.together.bot_here
    }

    pub(super) fn follow_together_bot(&mut self, entries: &[RosterEntry]) {
        let bot = entries.iter().find(|entry| entry.mri == TOGETHER_BOT_MRI);
        let together = &mut self.together;
        let was_here = std::mem::replace(&mut together.bot_here, bot.is_some());
        let for_all = bot.and_then(|bot| bot.together_for_all.clone());
        let was_for_all = std::mem::replace(&mut together.for_all, for_all).is_some();
        if together.for_all.is_some() {
            together.shown |= !was_for_all;
        } else if was_for_all || (was_here && bot.is_none()) {
            together.shown = false;
        }
        together.has_panorama = bot.is_some_and(|bot| bot.has_panorama);
        if was_here && bot.is_none() {
            together.scene = None;
            together.seats = Seats::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_settings::CallLayout;

    fn person(index: usize) -> RosterEntry {
        RosterEntry {
            mri: format!("8:orgid:p{index}"),
            display_name: format!("P{index}"),
            ..RosterEntry::default()
        }
    }

    fn bot(for_all: Option<&str>) -> RosterEntry {
        RosterEntry {
            mri: TOGETHER_BOT_MRI.into(),
            has_video: true,
            together_for_all: for_all.map(str::to_owned),
            ..RosterEntry::default()
        }
    }

    fn meeting(people: usize) -> CallModel {
        let mut model = CallModel::incoming("Standup", "8:orgid:caller", "Cara");
        model.tiles.clear();
        model.kind = CallKind::Meeting;
        model.apply(calling::CallUpdate::State(calling::CallState::Connected {
            since: std::time::Instant::now(),
        }));
        model.apply(calling::CallUpdate::Roster(
            (0..people).map(person).collect(),
        ));
        model
    }

    fn roster(model: &mut CallModel, bot: Option<RosterEntry>) {
        let entries = (0..3).map(person).chain(bot).collect();
        model.apply(calling::CallUpdate::Roster(entries));
    }

    #[test]
    fn it_needs_four_people_unless_you_organize() {
        assert!(!meeting(2).can_use_together());
        assert!(meeting(3).can_use_together());
        let mut own = meeting(0);
        own.organizer = true;
        assert!(own.can_use_together());
        own.kind = CallKind::Direct;
        assert!(!own.can_use_together());
    }

    #[test]
    fn the_organizer_brings_everybody_in_and_out() {
        let mut model = meeting(3);
        roster(&mut model, Some(bot(None)));
        assert!(!model.together.shown, "somebody else looks at it");
        roster(&mut model, Some(bot(Some("8:orgid:p0"))));
        assert!(model.together.shown);
        model.together.shown = false;
        roster(&mut model, Some(bot(Some("8:orgid:p0"))));
        assert!(!model.together.shown, "you left it yourself");
        model.together.shown = true;
        roster(&mut model, Some(bot(None)));
        assert!(!model.together.shown);
    }

    #[test]
    fn it_ends_when_the_bot_leaves_and_waits_until_it_came() {
        let mut model = meeting(3);
        model.together.shown = true;
        roster(&mut model, None);
        assert!(model.together.shown, "the bot is on its way");
        roster(&mut model, Some(bot(None)));
        assert!(model.together.shown);
        assert_eq!(model.tiles.len(), 3, "the bot is nobody in the meeting");
        roster(&mut model, None);
        assert!(!model.together.shown);
    }

    #[test]
    fn shared_content_takes_the_large_place_below_the_wide_picture() {
        let mut model = meeting(3);
        model.together.shown = true;
        let wide = RosterEntry {
            has_panorama: true,
            ..bot(None)
        };
        roster(&mut model, Some(wide));
        assert!(model.shows_together() && !model.shows_panorama());
        model.screen_sharer = Some("8:orgid:p0".into());
        assert!(model.shows_panorama() && !model.shows_together());
        assert_eq!(model.effective_layout(), CallLayout::Together);
        model.set_content_aside(true);
        assert!(model.shows_together() && !model.shows_panorama());

        model.set_content_aside(false);
        roster(&mut model, Some(bot(None)));
        assert_eq!(model.effective_layout(), CallLayout::Gallery);
    }

    #[test]
    fn only_the_organizer_changes_the_scene_of_everyone() {
        let mut model = meeting(3);
        model.together.shown = true;
        model.own_role = Some(MeetingRole::Presenter);
        roster(&mut model, Some(bot(None)));
        assert!(model.can_choose_scene());
        roster(&mut model, Some(bot(Some("8:orgid:p0"))));
        assert!(!model.can_choose_scene());
        model.organizer = true;
        assert!(model.can_choose_scene());
    }
}
