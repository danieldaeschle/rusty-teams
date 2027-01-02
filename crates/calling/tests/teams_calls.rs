//! What we send in a call against what Teams web sends, see `fixtures/teams_calls.json`. The
//! server and the other people see these.

#[path = "../../chatsvc/tests/contract/mod.rs"]
mod contract;

use calling::MeetingOptions;
use calling::breakout_rooms::{self, BreakoutRoom, RoomPerson, RoomSettings};
use calling::green_room::start_meeting_body;
use calling::interpretation::{join_group_body, leave_group_body};
use calling::meeting_timer::{MeetingTimerState, update_meeting_states_body};
use calling::organizer::{self, Invitee, Target};
use calling::signaling::{self, Callee, LeaveReason, MeetingTarget, Participant};
use calling::transfer::Replacement;
use calling::trouter_events::CallbackLinks;
use calling::whiteboard::BoardAddress;
use serde_json::{Value, json};

fn check(name: &str, body: Value) {
    let fixtures: Value = serde_json::from_str(include_str!("fixtures/teams_calls.json")).unwrap();
    let expected = &fixtures["requests"][name];
    assert!(expected.is_object(), "no fixture for {name:?}");
    contract::check_body(name, expected, &body);
}

#[test]
fn a_call_says_what_teams_says() {
    let me = Participant {
        mri: "8:orgid:me".into(),
        display_name: "Ada".into(),
        endpoint_id: "endpoint".into(),
        participant_id: "participant".into(),
        language_id: "en-us".into(),
    };
    let from = || me.wire();
    let bo = "8:orgid:bo".to_owned();
    check(
        "raise the hand",
        signaling::raise_hand_body(from(), 1, Some(2)),
    );
    let states = ["state".to_owned()];
    check(
        "lower a hand",
        signaling::remove_states_body(from(), 2, &states),
    );
    check(
        "lower all hands",
        signaling::remove_all_hands_body(from(), 3),
    );
    check(
        "together mode for everyone",
        organizer::together_for_all_body(from(), 4, &me.mri),
    );
    check(
        "stop together mode for everyone",
        signaling::stop_together_for_all_body(from(), 4),
    );
    check(
        "spotlight somebody",
        organizer::spotlight_body(from(), 4, &bo, &me.mri),
    );
    check(
        "spotlight yourself",
        organizer::spotlight_body(from(), 5, &me.mri, &me.mri),
    );
    check(
        "take control of the breakout rooms",
        organizer::manage_rooms_body(from(), 6),
    );
    let everyone = [bo.clone()];
    check(
        "mute somebody",
        organizer::mute_participants_body(from(), &everyone),
    );
    check(
        "mute somebody",
        organizer::mute_everyone_body(from(), &everyone),
    );
    let callbacks = CallbackLinks::new("https://trouter.example/v4/f/x/", "call");
    let status = callbacks.conversation("updateParticipantPropertiesStatus");
    check(
        "change the own name in a meeting",
        organizer::rename_body(&me, "Ada L", 1, &status, "operation"),
    );
    let target = || Target {
        mri: &bo,
        display_name: "Bo",
    };
    let admit = organizer::admit_body(from(), target(), &callbacks, "cause");
    check("admit somebody", admit);
    let join = signaling::join_content_share_body(&me, &callbacks);
    check("join shared content", join);
    let links = signaling::content_share_links_body(&me, &callbacks);
    check("move shared content to another address", links);
    let share = signaling::share_content_body(&me, "identifier", &callbacks);
    check("share a whiteboard", share);
    let address = BoardAddress {
        url: "https://app.whiteboard.microsoft.com/meeting".into(),
        pass_through: Some(r#"{"file":1}"#.into()),
    };
    let state = signaling::board_state_body(&me, 1, &address);
    assert_eq!(
        serde_json::from_str::<Value>(state["sessionState"].as_str().unwrap()).unwrap(),
        json!({"url": address.url, "passThrough": r#"{"file":1}"#}),
    );
    check("tell the address of the shared whiteboard", state);
    let end = signaling::end_content_share_body(&me);
    check("stop sharing a whiteboard", end);
    let remove = organizer::remove_participant_body(from(), target(), &callbacks);
    check("remove somebody", remove);
    let invitee = Invitee {
        callee: Callee {
            mri: bo.clone(),
            display_name: "Bo".into(),
        },
        participant_id: "participant-bo".into(),
        replaces: Some(Replacement {
            link: "https://calls.example/replacement".into(),
            participant_id: Some("leg-bo".into()),
        }),
    };
    let chat = organizer::group_chat_for("19:group@thread.v2", false);
    let merge = organizer::add_participants_body(from(), &[invitee], chat, None, None, &callbacks);
    check("merge two calls", merge);
    let room = Invitee {
        callee: Callee {
            mri: "8:orgid:room".into(),
            display_name: "Aurora".into(),
        },
        participant_id: "participant-room".into(),
        replaces: None,
    };
    let chat = organizer::group_chat_for("19:meeting@thread.v2", true);
    let meeting = MeetingTarget {
        thread_id: "19:meeting@thread.v2".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    };
    let invite = organizer::add_participants_body(
        from(),
        &[room],
        chat,
        Some(&meeting),
        Some(4660),
        &callbacks,
    );
    check("invite a room close by", invite);
    check("lock the meeting", organizer::lock_body(from(), true, 6));
    check("leave", signaling::leave_body(&me, LeaveReason::Hangup));
    check("leave", signaling::leave_body(&me, LeaveReason::Cancel));
    check("end for everyone", signaling::end_for_all_body(&me));
    check("decline a call", signaling::decline_body());
    check("say that it rings", signaling::ringing_body(&me));
    let timer = MeetingTimerState::default();
    let change = update_meeting_states_body(from(), &timer, "https://trouter.example", "operation");
    check("change the meeting timer", change);
    let status = "https://trouter.example";
    let join = join_group_body(from(), "group", status, "operation");
    check("listen to an interpreter", join);
    let leave = leave_group_body(from(), "group", status, "operation");
    check("go back to the original sound", leave);
    let start = start_meeting_body(from(), 3, status, "operation");
    check("start the meeting from the green room", start);
}

#[test]
fn an_organizer_gives_roles_as_teams_does() {
    let person =
        |name: &str| json!({"mri": format!("8:orgid:{name}"), "objectId": name, "upn": name});
    let option = |name: &str, value: &str| json!({"name": name, "currentValue": value});
    let answer = json!({
        "options": [
            option("AutoAdmittedUsers", "Everyone"),
            option("PresenterOption", "Everyone"),
            option("AttendeeRestrictions", "UnRestricted"),
            option("AllowMeetingChat", "Enabled"),
            {"name": "AllowTeamsMeetingReactions", "currentValue": true},
            option("AutoRecordAndTranscribeMode", "Off"),
            {"name": "CoOrganizers", "selectedPeople": [], "maxPeopleSelectionAllowed": 10},
            {
                "name": "Interpretation", "currentValue": false, "interpreters": [],
                "languages": ["en", "de"],
            },
        ],
        "invitees": [person("bo")],
    });
    let before = MeetingOptions::from_response(&answer).unwrap();
    let mut after = before.clone();
    after.co_organizers.as_mut().unwrap().toggle("8:orgid:bo");
    let writes = before.changes(&after);
    check("choose co-organizers", writes[0].body());
    let mut after = before.clone();
    let interpreters = after.interpreters.as_mut().unwrap();
    interpreters.turn(true);
    interpreters.groups[0].people = interpreters.people.clone();
    interpreters.groups[0].source = "en".into();
    interpreters.groups[0].target = "de".into();
    check("set interpreters", before.changes(&after)[0].body());
}

#[test]
fn an_organizer_manages_rooms_as_teams_does() {
    let target = MeetingTarget {
        thread_id: "19:meeting_one@thread.v2".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    };
    let mut room = BreakoutRoom::new("Room 1".into(), target);
    let person = RoomPerson {
        mri: "8:orgid:bo".into(),
        upn: Some("bo@example.com".into()),
    };
    room.people = vec![person.clone()];
    let rooms = [room.target.clone()];
    let create = breakout_rooms::create_body(&["Room 1".into()], &[vec![person]]);
    check("create breakout rooms", create);
    check("add a breakout room", breakout_rooms::add_body("Room 2"));
    let change = json!({"rooms": breakout_rooms::change_body(&[room])});
    check("change breakout rooms", change);
    check("open breakout rooms", breakout_rooms::open_body(&rooms));
    check("close breakout rooms", breakout_rooms::close_body(&rooms));
    let announce = breakout_rooms::announce_body(&rooms, "Five minutes left");
    check("announce to breakout rooms", announce);
    let mut settings = RoomSettings::default();
    check("save the breakout room settings", settings.body());
    let bo = RoomPerson {
        mri: "8:orgid:bo".into(),
        upn: Some("bo@example.com".into()),
    };
    settings.set_manager(&bo, true);
    check("choose who manages the breakout rooms", settings.body());
}

#[test]
fn facilitator_meeting_option_write_matches_teams() {
    let before = MeetingOptions::from_response(&json!({"options": [
        {"name": "AutoAdmittedUsers", "type": "List", "currentValue": "EveryoneInCompany"},
        {"name": "PresenterOption", "type": "List", "currentValue": "Everyone"},
        {"name": "AttendeeRestrictions", "type": "BitMask", "currentValue": "UnRestricted"},
        {"name": "AllowMeetingChat", "type": "List", "currentValue": "Enabled"},
        {"name": "IsGroupCopilotEnabled", "type": "Boolean", "currentValue": false, "isDisabled": false}
    ]}))
    .unwrap();
    let mut enabled = before.clone();
    enabled.facilitator = Some(true);
    let enable_writes = before.changes(&enabled);
    assert_eq!(enable_writes.len(), 1);
    check(
        "toggle Facilitator in meeting options",
        enable_writes[0].body(),
    );
    let disable_writes = enabled.changes(&before);
    assert_eq!(disable_writes.len(), 1);
    check(
        "toggle Facilitator in meeting options",
        disable_writes[0].body(),
    );
    check(
        "toggle Facilitator in call",
        calling::meeting_options::facilitator_body(true),
    );
    check(
        "toggle Facilitator in call",
        calling::meeting_options::facilitator_body(false),
    );
}

#[test]
fn green_room_meeting_option_write_matches_teams() {
    let before = MeetingOptions::from_response(&json!({"options": [
        {"name": "AutoAdmittedUsers", "type": "List", "currentValue": "EveryoneInCompany"},
        {"name": "PresenterOption", "type": "List", "currentValue": "OrganizerOnly"},
        {"name": "AllowMeetingChat", "type": "List", "currentValue": "Enabled"},
        {"name": "StagingRoomEnabled", "type": "Boolean", "currentValue": false}
    ]}))
    .unwrap();
    let mut on = before.clone();
    on.green_room = Some(true);
    for writes in [before.changes(&on), on.changes(&before)] {
        assert_eq!(writes.len(), 1);
        check(
            "turn the green room on or off in meeting options",
            writes[0].body(),
        );
    }
}
