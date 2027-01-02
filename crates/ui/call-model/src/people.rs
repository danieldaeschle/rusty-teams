use std::sync::LazyLock;

use calling::{MeetingRole, Modality};
use regex::Regex;

use super::model::{CallKind, CallModel, Tile, TileState};

const BOT_PREFIX: &str = "28:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonRow {
    pub mri: String,
    pub name: String,
    pub renamed: bool,
    pub user_id: Option<String>,
    pub own: bool,
    pub label: Option<&'static str>,
    pub on_hold: bool,
    pub muted: bool,
    pub mic_blocked: bool,
    pub camera_on: bool,
    pub camera_blocked: bool,
    pub hand: Option<usize>,
    pub ringing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LobbyRow {
    pub mri: String,
    pub name: String,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeopleGroup {
    pub title: &'static str,
    pub rows: Vec<PersonRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PeopleSections {
    pub count: usize,
    pub lobby: Vec<LobbyRow>,
    pub hands: Vec<PersonRow>,
    pub groups: Vec<PeopleGroup>,
}

impl PeopleSections {
    /// Only the people whose name has a word that starts with each word of `query`. Someone
    /// with a raised hand shows once, among all others.
    pub fn found(mut self, query: &str) -> PeopleSections {
        if query.trim().is_empty() {
            return self;
        }
        let query = store::folded_name(query);
        let fits = |name: &str| app_base::fuzzy::starts_words(&query, &store::folded_name(name));
        self.lobby.retain(|row| fits(&row.name));
        self.hands.clear();
        for group in &mut self.groups {
            group.rows.retain(|row| fits(&row.name));
        }
        self.groups.retain(|group| !group.rows.is_empty());
        self
    }
}

/// Teams names the role of the organizer only.
fn role_label(role: MeetingRole) -> Option<&'static str> {
    (role == MeetingRole::Organizer).then(|| crate::i18n::tr_static("calls.model.role_organizer"))
}

/// One person of the list with the role the meeting gave them, if it is known.
type RoleRow = (Option<MeetingRole>, PersonRow);

/// Without role setup nobody is an attendee. An unknown role says nothing.
fn has_role_setup(rows: &[RoleRow]) -> bool {
    rows.iter()
        .any(|(role, _)| *role == Some(MeetingRole::Attendee))
}

fn group_title(role: MeetingRole) -> &'static str {
    match role {
        MeetingRole::Organizer => crate::i18n::tr_static("calls.model.group_organizers"),
        MeetingRole::Presenter => crate::i18n::tr_static("calls.model.group_presenters"),
        MeetingRole::Attendee => crate::i18n::tr_static("calls.model.group_attendees"),
    }
}

fn tile_row(model: &CallModel, tile: &Tile, role: Option<MeetingRole>) -> PersonRow {
    let attendee = role != Some(MeetingRole::Organizer) && role != Some(MeetingRole::Presenter);
    PersonRow {
        mri: tile.mri.clone(),
        name: tile.name.clone(),
        renamed: tile.renamed,
        user_id: tile.user_id.clone(),
        own: false,
        label: role.and_then(role_label),
        on_hold: tile.on_hold,
        muted: tile.muted,
        mic_blocked: attendee && !model.attendee_allowed(&tile.mri, Modality::Mic),
        camera_on: tile.has_video,
        camera_blocked: attendee && !model.attendee_allowed(&tile.mri, Modality::Camera),
        hand: tile.hand.map(|rank| model.hand_position(rank)),
        ringing: tile.state == TileState::Invited,
    }
}

/// The characters Teams takes in a changed name: letters, digits, space, `_`, `(`, `)` and `-`.
pub fn is_meeting_name(name: &str) -> bool {
    static OTHERS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[^\u{0591}-\u{07FF}\u{FB1D}-\u{FDFD}\u{FE70}-\u{FEFC}\p{L}\p{N} _()\-]")
            .expect("valid pattern")
    });
    !OTHERS.is_match(name)
}

/// The own id once let in. In the lobby you are not among the people yet.
fn own_mri_inside(model: &CallModel) -> Option<&String> {
    model.own_mri.as_ref().filter(|_| !model.lobby)
}

fn own_row(model: &CallModel, role: Option<MeetingRole>) -> Option<PersonRow> {
    let mri = own_mri_inside(model)?.clone();
    Some(PersonRow {
        mri,
        name: (model.own_renamed.clone()).unwrap_or_else(|| app_base::ui_locale::tr("common.you")),
        renamed: model.own_renamed.is_some(),
        user_id: None,
        own: true,
        label: role.and_then(role_label),
        on_hold: false,
        muted: model.muted,
        mic_blocked: false,
        camera_on: model.camera_on,
        camera_blocked: false,
        hand: model.own_hand.map(|rank| model.hand_position(rank)),
        ringing: false,
    })
}

fn by_name(rows: &mut [PersonRow]) {
    rows.sort_by_cached_key(|row| (!row.own, store::name_sort_key(&row.name)));
}

fn role_groups(rows: &[RoleRow]) -> Vec<PeopleGroup> {
    [
        MeetingRole::Organizer,
        MeetingRole::Presenter,
        MeetingRole::Attendee,
    ]
    .into_iter()
    .filter_map(|role| {
        let mut group: Vec<PersonRow> = rows
            .iter()
            .filter(|(row_role, _)| row_role.unwrap_or(MeetingRole::Attendee) == role)
            .map(|(_, row)| row.clone())
            .collect();
        by_name(&mut group);
        (!group.is_empty()).then_some(PeopleGroup {
            title: group_title(role),
            rows: group,
        })
    })
    .collect()
}

fn everyone(in_meeting: bool, rows: Vec<RoleRow>) -> Vec<PeopleGroup> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<PersonRow> = rows.into_iter().map(|(_, row)| row).collect();
    by_name(&mut rows);
    let title = if in_meeting {
        crate::i18n::tr_static("calls.model.in_this_meeting")
    } else {
        crate::i18n::tr_static("calls.model.in_this_call")
    };
    vec![PeopleGroup { title, rows }]
}

/// How many people the People list shows: everyone in the call or being rung,
/// the user included, without the lobby and bots. Same count as
/// [`people_sections`], without building the rows.
pub fn people_count(model: &CallModel) -> usize {
    let others = model
        .tiles
        .iter()
        .filter(|tile| !tile.mri.starts_with(BOT_PREFIX))
        .filter(|tile| matches!(tile.state, TileState::Present | TileState::Invited))
        .count();
    others + usize::from(own_mri_inside(model).is_some())
}

pub fn people_sections(model: &CallModel) -> PeopleSections {
    let in_meeting = model.kind == CallKind::Meeting;
    let own_role = model
        .own_role
        .or_else(|| model.can_manage().then_some(MeetingRole::Organizer))
        .filter(|_| in_meeting);
    let mut rows: Vec<RoleRow> = Vec::new();
    let mut lobby = Vec::new();
    for tile in model
        .tiles
        .iter()
        .filter(|tile| !tile.mri.starts_with(BOT_PREFIX))
    {
        match tile.state {
            TileState::InLobby => lobby.push(LobbyRow {
                mri: tile.mri.clone(),
                name: tile.name.clone(),
                user_id: tile.user_id.clone(),
            }),
            TileState::Present | TileState::Invited => {
                let role = tile.role.filter(|_| in_meeting);
                rows.push((role, tile_row(model, tile, role)));
            }
            TileState::Left => {}
        }
    }
    if let Some(own) = own_row(model, own_role) {
        rows.push((own_role, own));
    }
    let count = rows.len();
    let mut hands: Vec<PersonRow> = rows
        .iter()
        .filter(|(_, row)| row.hand.is_some())
        .map(|(_, row)| row.clone())
        .collect();
    hands.sort_by_key(|row| row.hand);
    let groups = if in_meeting && has_role_setup(&rows) {
        role_groups(&rows)
    } else {
        everyone(in_meeting, rows)
    };
    PeopleSections {
        count,
        lobby,
        hands,
        groups,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use calling::{
        AttendeeLimits, CallState, CallUpdate, MeetingCapability, PublishedState, RaisedHand,
        RosterEntry,
    };

    use super::*;

    fn entry(mri: &str, name: &str, role: Option<MeetingRole>) -> RosterEntry {
        RosterEntry {
            mri: mri.into(),
            display_name: name.into(),
            role,
            ..RosterEntry::default()
        }
    }

    fn raised(mut entry: RosterEntry, rank: u64) -> RosterEntry {
        entry.hand = Some(RaisedHand {
            state_id: format!("s-{rank}"),
            rank,
        });
        entry
    }

    fn meeting(entries: Vec<RosterEntry>) -> CallModel {
        let mut model = CallModel::meeting("Standup", true);
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".into(),
        });
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        model.apply(CallUpdate::Roster(entries));
        model
    }

    fn titles(sections: &PeopleSections) -> Vec<&'static str> {
        sections.groups.iter().map(|group| group.title).collect()
    }

    #[test]
    fn remote_hold_updates_gallery_and_people_without_holding_the_meeting() {
        let mut guest = entry("guest", "Ana", Some(MeetingRole::Attendee));
        let mut model = meeting(vec![guest.clone()]);
        model.apply(CallUpdate::Speakers(vec![guest.mri.clone()]));
        assert!(model.tile_speaking(&model.tiles[0]));
        for held in [true, false] {
            guest.on_hold = held;
            model.apply(CallUpdate::Roster(vec![guest.clone()]));
            let tile = model.visible_tiles()[0];
            assert_eq!(tile.state, TileState::Present);
            assert_eq!(model.tile_caption(tile), held.then_some("On hold"));
            assert_eq!(model.tile_speaking(tile), !held);
            assert_eq!(model.hold, calling::HoldState::Active);
            let sections = people_sections(&model);
            assert_eq!(sections.count, 2);
            assert_eq!(people_count(&model), sections.count);
            let row = sections
                .groups
                .iter()
                .flat_map(|group| &group.rows)
                .find(|row| row.mri == guest.mri)
                .unwrap();
            assert_eq!(row.on_hold, held);
            assert!(!row.muted);
        }
    }

    fn names(group: &PeopleGroup) -> Vec<&str> {
        group.rows.iter().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn a_meeting_groups_by_role_and_keeps_only_the_groups_that_exist() {
        let model = meeting(vec![
            entry("8:orgid:me", "Me", Some(MeetingRole::Organizer)),
            entry("8:orgid:a", "Ana", Some(MeetingRole::Attendee)),
            entry("8:orgid:b", "bo", Some(MeetingRole::Attendee)),
            entry("8:orgid:c", "Cy", None),
        ]);
        let sections = people_sections(&model);
        assert_eq!(titles(&sections), vec!["Organizers", "Attendees"]);
        assert_eq!(names(&sections.groups[0]), vec!["You"]);
        assert_eq!(names(&sections.groups[1]), vec!["Ana", "bo", "Cy"]);
        assert_eq!(sections.count, 4);
        assert_eq!(people_count(&model), sections.count);
    }

    #[test]
    fn a_search_keeps_the_people_and_groups_with_that_name() {
        let model = meeting(vec![
            entry("8:orgid:a", "Anna Kern", Some(MeetingRole::Presenter)),
            entry("8:orgid:b", "Ben Frei", Some(MeetingRole::Attendee)),
        ]);
        let all = people_sections(&model);
        let found = all.clone().found("fre");
        assert_eq!(found.groups.len(), 1);
        assert_eq!(names(&found.groups[0]), ["Ben Frei"]);
        assert_eq!(found.count, all.count);
        assert_eq!(all.clone().found("  "), all);
        assert!(all.found("xyz").groups.is_empty());
    }

    #[test]
    fn a_meeting_without_role_setup_is_one_list_that_names_the_organizer() {
        let model = meeting(vec![
            entry("8:orgid:me", "Me", Some(MeetingRole::Presenter)),
            entry("8:orgid:o", "Olga", Some(MeetingRole::Organizer)),
            entry("8:orgid:p", "Pia", Some(MeetingRole::Presenter)),
            entry("8:orgid:r", "Ringing", None),
        ]);
        let sections = people_sections(&model);
        assert_eq!(titles(&sections), vec!["In this meeting"]);
        let labels: Vec<_> = sections.groups[0]
            .rows
            .iter()
            .map(|row| (row.name.as_str(), row.label))
            .collect();
        assert_eq!(
            labels,
            [
                ("You", None),
                ("Olga", Some("Organizer")),
                ("Pia", None),
                ("Ringing", None),
            ]
        );
    }

    #[test]
    fn being_the_only_attendee_shows_the_role_groups() {
        let model = meeting(vec![
            entry("8:orgid:me", "Me", Some(MeetingRole::Attendee)),
            entry("8:orgid:p", "Pia", Some(MeetingRole::Presenter)),
        ]);
        assert_eq!(
            titles(&people_sections(&model)),
            vec!["Presenters", "Attendees"]
        );
    }

    #[test]
    fn direct_and_group_calls_show_one_flat_list_without_role_labels() {
        let mut model = CallModel::people(
            "Team",
            &[
                ("8:orgid:a".into(), "Ana".into()),
                ("8:orgid:b".into(), "Bo".into()),
            ],
        );
        model.apply(CallUpdate::OwnIdentity {
            mri: "8:orgid:me".into(),
        });
        model.apply(CallUpdate::State(CallState::Connected {
            since: Instant::now(),
        }));
        let sections = people_sections(&model);
        assert_eq!(titles(&sections), vec!["In this call"]);
        assert_eq!(names(&sections.groups[0]), vec!["You", "Ana", "Bo"]);
        assert!(
            sections.groups[0]
                .rows
                .iter()
                .all(|row| row.label.is_none())
        );
        assert!(sections.groups[0].rows[1].ringing);
    }

    #[test]
    fn raised_hands_queue_in_raise_order_and_the_lobby_stays_out_of_the_groups() {
        let mut waiting = entry("8:orgid:w", "Wen", Some(MeetingRole::Attendee));
        waiting.in_lobby = true;
        let model = meeting(vec![
            entry("8:orgid:me", "Me", Some(MeetingRole::Organizer)),
            raised(entry("8:orgid:a", "Ana", None), 7),
            raised(entry("8:orgid:b", "Bo", None), 3),
            waiting,
        ]);
        let sections = people_sections(&model);
        let queue: Vec<(&str, Option<usize>)> = sections
            .hands
            .iter()
            .map(|row| (row.name.as_str(), row.hand))
            .collect();
        assert_eq!(queue, vec![("Bo", Some(1)), ("Ana", Some(2))]);
        assert_eq!(titles(&sections), vec!["In this meeting"]);
        assert_eq!(sections.lobby.len(), 1);
        assert_eq!(sections.lobby[0].name, "Wen");
        assert_eq!(sections.count, 3);
        assert_eq!(people_count(&model), sections.count);
    }

    #[test]
    fn waiting_in_the_lobby_you_are_not_listed_until_let_in() {
        let mut model = meeting(Vec::new());
        for (lobby, listed) in [(true, 0), (false, 1)] {
            model.apply(CallUpdate::Lobby(lobby));
            let sections = people_sections(&model);
            assert_eq!(sections.groups.len(), listed);
            assert_eq!((sections.count, people_count(&model)), (listed, listed));
        }
    }

    #[test]
    fn bots_stay_out_and_the_own_role_falls_back_to_the_organizer_flag() {
        let model = meeting(vec![entry(
            "28:recorder",
            "Recorder",
            Some(MeetingRole::Presenter),
        )]);
        let sections = people_sections(&model);
        assert_eq!(sections.count, 1);
        assert_eq!(people_count(&model), sections.count);
        assert_eq!(sections.groups[0].title, "In this meeting");
        assert_eq!(sections.groups[0].rows[0].label, Some("Organizer"));
    }

    #[test]
    fn only_attendees_show_blocked_microphones() {
        let blocked = AttendeeLimits {
            mic_blocked: Some(PublishedState {
                state_id: "x".into(),
                rank: 1,
            }),
            ..AttendeeLimits::default()
        };
        let mut limited = entry("8:orgid:a", "Ana", Some(MeetingRole::Attendee));
        limited.limits = blocked.clone();
        let mut presenter = entry("8:orgid:p", "Pia", Some(MeetingRole::Presenter));
        presenter.limits = blocked;
        let mut model = meeting(vec![
            limited,
            presenter,
            entry("8:orgid:b", "Bo", Some(MeetingRole::Attendee)),
        ]);
        model.apply(CallUpdate::Capability(MeetingCapability {
            attendee_camera_off: true,
            ..MeetingCapability::default()
        }));
        let sections = people_sections(&model);
        let attendees = sections
            .groups
            .iter()
            .find(|group| group.title == "Attendees")
            .unwrap();
        assert!(attendees.rows[0].mic_blocked && !attendees.rows[1].mic_blocked);
        assert!(attendees.rows.iter().all(|row| row.camera_blocked));
        let presenters = sections
            .groups
            .iter()
            .find(|group| group.title == "Presenters")
            .unwrap();
        assert!(!presenters.rows[0].mic_blocked && !presenters.rows[0].camera_blocked);
    }

    #[test]
    fn a_one_to_one_call_turns_into_a_group_when_a_third_person_joins() {
        let mut model = CallModel::people("Ana", &[("8:orgid:a".into(), "Ana".into())]);
        model.apply(CallUpdate::Roster(vec![entry("8:orgid:a", "Ana", None)]));
        assert_eq!(model.kind, CallKind::Direct);
        model.apply(CallUpdate::Roster(vec![
            entry("8:orgid:a", "Ana", None),
            entry("8:orgid:b", "Bo", None),
        ]));
        assert_eq!(model.kind, CallKind::Group);
    }

    #[test]
    fn a_changed_name_replaces_the_own_one_and_goes_away_again() {
        let mut model = meeting(Vec::new());
        let renamed = |name: Option<&str>| {
            let mut ana = entry("8:orgid:ana", "Ana", None);
            ana.renamed = name.map(str::to_owned);
            CallUpdate::Roster(vec![ana])
        };
        for (name, shown) in [(None, "Ana"), (Some("Annie"), "Annie"), (None, "Ana")] {
            model.apply(renamed(name));
            assert_eq!(model.tiles[0].name, shown);
            assert_eq!(model.tiles[0].renamed, name.is_some());
        }

        // Teams can leave out the own name: the last one stays, instead of none.
        model.apply(renamed(Some("Annie")));
        model.apply(CallUpdate::Roster(vec![entry("8:orgid:ana", "", None)]));
        assert_eq!(model.tiles[0].name, "Annie");
        model.apply(renamed(None));
        assert_eq!(model.tiles[0].name, "Ana");
        assert!(!model.tiles[0].renamed);
    }

    #[test]
    fn a_name_for_the_meeting_has_letters_digits_and_a_few_signs() {
        for name in ["Ana (she) - B_2", "Zoë Müller", "李小龙", "محمد", ""] {
            assert!(is_meeting_name(name), "{name}");
        }
        for name in ["Ana!", "a@b", "O'Neil", "Ana 🎉"] {
            assert!(!is_meeting_name(name), "{name}");
        }
    }
}
