//! What the accessibility tree says about the window of a call.

use std::time::Instant;

use app_call::views::call_breakout::toggle_breakout_panel;
use app_call::views::rename_self::EDITED_MARK;
use app_call_model::caption_style::{CaptionHeight, CaptionSize};
use app_call_model::demo::{demo_options, demo_rooms};
use calling::captions::{CaptionEntry, CaptionIdSource, CaptionState};
use calling::together::{Seat, Seats, TOGETHER_BOT_MRI, TOGETHER_PANORAMA};
use calling::{
    CallCommand, CallUpdate, MeetingCapability, MeetingRole, RaisedHand, Replacement, RoomsRequest,
    RosterEntry, VideoKey, VideoPicture,
};
use gpui_kit::{
    AccessibleAction, AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, point,
    px, size,
};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;

use super::button_speech_tests::mute_controls;
use super::call_transcript::TranscriptPanel;
use super::chat_list_speech_tests::{change, node, nodes, offers, press, tree};
use crate::app_state::AppState;
use crate::call::{ActiveCall, OptionsDialog};
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{
    call_window_context, collect, consult_calls, gallery_call, mount, sharing_call,
};

const ME: &str = "8:orgid:guard-me";

pub(super) struct CallWindow {
    pub(super) visual: VisualTestContext,
    pub(super) app: Entity<AppState>,
    sent: UnboundedReceiver<CallCommand>,
}

impl CallWindow {
    pub(super) fn open(cx: &mut TestAppContext, mut call: ActiveCall, width: f32) -> Self {
        let (commands, sent) = tokio::sync::mpsc::unbounded_channel();
        call.commands = commands;
        let (handle, app) = mount(cx);
        let mut main = VisualTestContext::from_window(handle, cx);
        change(&mut main, &app, |state, cx| {
            state.call = Some(call);
            cx.notify();
        });
        let mut visual = call_window_context(&mut main);
        visual.simulate_resize(size(px(width), px(900.)));
        visual.update(|window, _| window.activate_a11y_for_test());
        collect(&mut visual, None);
        CallWindow { visual, app, sent }
    }

    pub(super) fn resize(&mut self, width: f32) {
        self.visual.simulate_resize(size(px(width), px(900.)));
        collect(&mut self.visual, None);
    }

    pub(super) fn change(&mut self, change_call: impl FnOnce(&mut ActiveCall)) {
        change(&mut self.visual, &self.app, |state, cx| {
            change_call(state.call.as_mut().unwrap());
            cx.notify();
        });
    }

    fn apply(&mut self, update: CallUpdate) {
        self.change(|call| call.model.apply(update));
    }

    fn click(&mut self, name: &str) {
        press(&mut self.visual, name, AccessibleAction::Click);
    }

    fn button(&mut self, name: &str) -> Value {
        node(&mut self.visual, "Button", name)
    }

    /// Answers the last request about the breakout rooms like the service.
    fn answer_rooms(&mut self) {
        self.change(|call| {
            let board = &mut call.model.breakout_board;
            let mut rooms = board.loaded.clone().unwrap_or_default();
            demo_rooms(&mut rooms, board.running.clone().expect("a request"));
            board.settle(Ok(rooms));
        });
    }

    pub(super) fn commands(&mut self) -> Vec<CallCommand> {
        std::iter::from_fn(|| self.sent.try_recv().ok()).collect()
    }
}

fn read_texts(window: &mut CallWindow) -> Vec<String> {
    let read = tree(&mut window.visual);
    let texts = read
        .values()
        .filter_map(|node| node["aria"]["value"].as_str());
    texts.map(str::to_owned).collect()
}

fn person(mri: &str, name: &str) -> RosterEntry {
    RosterEntry {
        mri: mri.into(),
        display_name: name.into(),
        ..Default::default()
    }
}

/// A meeting that I organize: a hand is up, somebody is muted and somebody waits in the lobby.
pub(super) fn organized_meeting() -> ActiveCall {
    let mut call = gallery_call();
    let me = RosterEntry {
        organizer: true,
        role: Some(MeetingRole::Organizer),
        ..person(ME, "Me")
    };
    let mara = RosterEntry {
        muted: true,
        hand: Some(RaisedHand {
            state_id: "hand-1".into(),
            rank: 1,
        }),
        ..person("8:orgid:mara", "Mara Lindqvist")
    };
    let jonas = RosterEntry {
        has_video: true,
        ..person("8:orgid:jonas", "Jonas Ortega")
    };
    let anja = RosterEntry {
        in_lobby: true,
        ..person("8:orgid:anja", "Anja Vogel")
    };
    call.model.tiles.clear();
    call.model.apply(CallUpdate::OwnIdentity { mri: ME.into() });
    call.model
        .apply(CallUpdate::Roster(vec![me, mara, jonas, anja]));
    call.people_open = true;
    call
}

pub(super) fn open_side_panels(window: &mut CallWindow) {
    let app = window.app.clone();
    window.visual.update(|gpui_window, cx| {
        toggle_breakout_panel(&app, gpui_window, cx);
        let panel_app = app.clone();
        let panel = cx.new(|cx| TranscriptPanel::new(panel_app, gpui_window, cx));
        app.update(cx, |state, cx| state.open_call_transcript(panel.into(), cx));
    });
    collect(&mut window.visual, None);
}

/// One call for each test: a second one would be looked for in the window of the first.
fn every_control_has_a_name(cx: &mut TestAppContext, call: ActiveCall) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, call, 1700.);
    open_side_panels(&mut window);
    for consent in [false, true] {
        window.apply(CallUpdate::ConsentRequired(consent));
        for width in [1700., 760.] {
            window.resize(width);
            assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());
        }
    }
}

#[gpui_kit::test]
fn every_control_of_a_meeting_i_organize_has_a_name(cx: &mut TestAppContext) {
    every_control_has_a_name(cx, organized_meeting());
}

#[gpui_kit::test]
fn every_control_beside_shared_content_has_a_name(cx: &mut TestAppContext) {
    every_control_has_a_name(cx, sharing_call());
}

#[gpui_kit::test]
fn every_control_of_a_gallery_has_a_name(cx: &mut TestAppContext) {
    every_control_has_a_name(cx, gallery_call());
}

#[gpui_kit::test]
fn the_tools_of_a_call_say_whether_they_are_on(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    assert_eq!(window.button("Mic")["toggled"], "True");
    window.apply(CallUpdate::Muted(true));
    assert_eq!(window.button("Mic")["toggled"], "False");
    let people = window.button("People: 3, Raised hands (1)");
    assert_eq!(people["toggled"], "True");

    window.change(|call| call.model.audio_off = true);
    let mic = window.button("Mic");
    assert_eq!(mic["disabled"], true);
    assert_eq!(mic["description"], "Audio is off for this meeting");
    assert!(!offers(&mic, "Click"));
}

#[gpui_kit::test]
fn a_press_of_the_screen_reader_works_the_call(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    window.click("Mic");
    window.click("Admit, Anja Vogel");
    let sent = window.commands();
    assert!(
        matches!(&sent[..], [CallCommand::Mute(_), CallCommand::Admit { .. }]),
        "{sent:?}"
    );

    window.click("People: 3, Raised hands (1)");
    assert!(nodes(&mut window.visual, "Heading", "People (").is_empty());
    window.click("Reactions");
    window.click("Applause");
    assert!(nodes(&mut window.visual, "Button", "Applause").is_empty());
    window.click("Reactions");
    window.click("Raise hand");
    let sent = window.commands();
    assert!(
        matches!(
            &sent[..],
            [CallCommand::SendReaction(..), CallCommand::RaiseHand(_)]
        ),
        "{sent:?}"
    );
    window.click("Leave");
    let sent = window.commands();
    assert!(matches!(&sent[..], [CallCommand::Hangup]), "{sent:?}");
}

#[gpui_kit::test]
fn the_people_of_a_call_are_read_with_their_state(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    let read: Vec<Value> = nodes(&mut window.visual, "Group", "")
        .into_iter()
        .map(|group| group["label"].clone())
        .collect();
    for words in [
        "Mara Lindqvist, Muted",
        "Mara Lindqvist, Hand 1, Muted",
        "Jonas Ortega, Camera on",
        "Anja Vogel",
    ] {
        assert!(read.contains(&words.into()), "{words}: {read:?}");
    }
    node(&mut window.visual, "Heading", "Waiting in lobby (1)");
    window.button("Deny, Anja Vogel");
}

#[gpui_kit::test]
fn a_question_and_a_banner_are_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    window.apply(CallUpdate::ConsentRequired(true));
    let question = node(
        &mut window.visual,
        "Dialog",
        "This meeting is being recorded",
    );
    assert_eq!(
        question["description"],
        "Your microphone and camera stay off until you accept."
    );
    let texts = read_texts(&mut window);
    assert!(
        texts.contains(&"1 person is waiting in the lobby".into()),
        "{texts:?}"
    );
}

#[gpui_kit::test]
fn a_transfer_that_is_not_ready_is_reported_as_disabled(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (consult, held) = consult_calls();
    let mut window = CallWindow::open(cx, consult, 1200.);
    change(&mut window.visual, &window.app, |state, cx| {
        state.held_call = Some(held);
        cx.notify();
    });
    assert_eq!(window.button("Transfer")["disabled"], true);
    window.change(|call| call.replacement = Some(Replacement::of_call("https://cc/replacement")));
    assert!(offers(&window.button("Transfer"), "Click"));
}

#[gpui_kit::test]
fn on_a_small_stage_the_oldest_captions_are_cut_off(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 700.);
    window.visual.simulate_resize(size(px(700.), px(360.)));
    window.apply(CallUpdate::Captions(CaptionState::On));
    window.change(|call| {
        call.model.view.caption_height = CaptionHeight::Large;
        call.model.view.caption_size = CaptionSize::Large;
        for index in 0..5 {
            let caption = CaptionEntry {
                id: format!("line-{index}"),
                id_source: CaptionIdSource::Utterance,
                user_id: "8:orgid:mara".into(),
                display_name: "Mara Lindqvist".into(),
                text: "A long sentence that needs several lines. ".repeat(4),
                raw_text: None,
                is_final: Some(true),
            };
            call.model.note_caption(caption, Instant::now());
        }
    });
    tree(&mut window.visual);
    let mut bounds = |tag| window.visual.debug_bounds(tag).expect(tag);
    let (header, area) = (
        bounds("shell/islands/main/call-header"),
        bounds("call-captions-box"),
    );
    let (oldest, newest) = (bounds("call-caption-0"), bounds("call-caption-4"));
    assert!(area.top() >= header.bottom(), "{area:?} {header:?}");
    assert!(area.bottom() <= px(360.), "{area:?}");
    assert!(oldest.top() < area.top(), "{oldest:?} {area:?}");
    assert!(newest.bottom() <= area.bottom(), "{newest:?} {area:?}");
}

/// Two elements with one id would panic here, and lose a text in a release build.
#[gpui_kit::test]
fn captions_with_the_same_id_are_all_read(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    open_side_panels(&mut window);
    window.apply(CallUpdate::Captions(CaptionState::On));
    window.change(|call| {
        for text in ["Shall we start?", "The numbers look good."] {
            let caption = CaptionEntry {
                id: "speaker".into(),
                id_source: CaptionIdSource::Speaker,
                user_id: "8:orgid:mara".into(),
                display_name: "Mara Lindqvist".into(),
                text: text.into(),
                raw_text: None,
                is_final: Some(true),
            };
            call.model.note_caption(caption, Instant::now());
        }
    });
    let texts = read_texts(&mut window);
    for text in ["Shall we start?", "The numbers look good."] {
        let read = texts.iter().filter(|read| read.ends_with(text)).count();
        assert_eq!(
            read, 2,
            "once in the captions, once in the transcript: {texts:?}"
        );
    }
}

#[gpui_kit::test]
fn two_spotlighted_people_are_read_with_their_badges(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    window.change(|call| {
        call.people_open = false;
        for tile in &mut call.model.tiles {
            tile.spotlight = Some(1);
        }
    });
    assert_eq!(nodes(&mut window.visual, "Image", "Spotlight").len(), 2);
}

/// A meeting in Together mode: Jonas with a camera on the left, Mara without one on the right.
fn together_meeting() -> ActiveCall {
    let mut call = organized_meeting();
    call.people_open = false;
    call.model.together.shown = true;
    let mut roster: Vec<RosterEntry> = (call.model.tiles.iter())
        .map(|tile| RosterEntry {
            has_video: tile.has_video,
            muted: tile.muted,
            ..person(&tile.mri, &tile.name)
        })
        .collect();
    roster.push(RosterEntry {
        has_panorama: true,
        ..person(TOGETHER_BOT_MRI, "")
    });
    call.model.apply(CallUpdate::Roster(roster));
    let seat = |mri: &str, left| Seat {
        mri: mri.into(),
        left,
        top: 0.2,
        width: 0.4,
        height: 0.6,
    };
    let seats = vec![seat("8:orgid:jonas", 0.), seat("8:orgid:mara", 0.6)];
    call.model.together.seats = Seats {
        scene: seats.clone(),
        panorama: seats,
    };
    call
}

fn show_scene(window: &mut CallWindow) {
    change(&mut window.visual, &window.app, |state, cx| {
        let call = state.call.as_mut().unwrap();
        for (sender, height) in [(TOGETHER_BOT_MRI, 360), (TOGETHER_PANORAMA, 96)] {
            let picture = VideoPicture::solid(640, height, 17, 31, 53);
            (call.video).publish(VideoKey::Person(sender.into()), picture);
        }
        call.pictures.apply(&call.video, cx);
        cx.notify();
    });
    collect(&mut window.visual, None);
}

const JONAS_LABEL: &str = "seat-label-8:orgid:jonas";
const MARA_LABEL: &str = "seat-label-8:orgid:mara";

#[gpui_kit::test]
fn the_scene_names_who_speaks_and_who_is_under_the_pointer(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, together_meeting(), 1700.);
    show_scene(&mut window);
    assert_eq!(nodes(&mut window.visual, "Group", "Jonas Ortega").len(), 1);
    assert!(nodes(&mut window.visual, "Group", "Mara Lindqvist, Muted").is_empty());
    assert!(window.visual.debug_bounds(JONAS_LABEL).is_none());

    let scene = window.visual.debug_bounds("call-together").unwrap();
    let on_jonas = scene.origin + point(scene.size.width * 0.2, scene.size.height * 0.6);
    window
        .visual
        .simulate_mouse_move(on_jonas, None, Modifiers::default());
    collect(&mut window.visual, None);
    let label = window.visual.debug_bounds(JONAS_LABEL).unwrap();
    assert!(scene.contains(&label.origin) && scene.contains(&label.bottom_right()));
    assert!((label.center().x - on_jonas.x).abs() < px(2.));

    let outside = scene.origin + point(scene.size.width * 0.5, scene.size.height * 0.6);
    window
        .visual
        .simulate_mouse_move(outside, None, Modifiers::default());
    collect(&mut window.visual, None);
    assert!(window.visual.debug_bounds(JONAS_LABEL).is_none());
    window.apply(CallUpdate::Speakers(vec!["8:orgid:jonas".into()]));
    collect(&mut window.visual, None);
    assert!(window.visual.debug_bounds(JONAS_LABEL).is_some());
}

#[gpui_kit::test]
fn the_wide_picture_lies_above_the_shared_content(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = together_meeting();
    let sharer = "8:orgid:jonas".to_owned();
    call.model.apply(CallUpdate::ScreenShare(Some(sharer)));
    call.model.toggle_pin("8:orgid:mara");
    let mut window = CallWindow::open(cx, call, 1700.);
    show_scene(&mut window);
    let wide = window.visual.debug_bounds("call-together").unwrap();
    assert!(wide.size.width > wide.size.height * 6.);
    let content = "shell/islands/main/call-stage/share-content";
    let content = window.visual.debug_bounds(content).unwrap();
    assert!(content.top() >= wide.bottom(), "{content:?} {wide:?}");
    assert!(content.size.height > wide.size.height);
    let mara = "Mara Lindqvist, Muted, Pinned";
    assert_eq!(nodes(&mut window.visual, "Group", mara).len(), 1);
    assert!(window.visual.debug_bounds(MARA_LABEL).is_some());
}

#[gpui_kit::test]
fn a_meeting_on_hold_can_be_told_from_the_open_one(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (_, held) = consult_calls();
    let title = held.model.title.clone();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    change(&mut window.visual, &window.app, |state, cx| {
        state.held_call = Some(held);
        cx.notify();
    });
    window.button(&format!("Resume, {title}"));
    window.button(&format!("Leave, {title}"));
    let texts = read_texts(&mut window);
    assert!(texts.contains(&title), "{texts:?}");
    assert!(texts.contains(&"On hold".into()), "{texts:?}");
}

#[gpui_kit::test]
fn the_breakout_rooms_are_read_and_set_up_by_a_press(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    let app = window.app.clone();
    window
        .visual
        .update(|gpui_window, cx| toggle_breakout_panel(&app, gpui_window, cx));
    window.answer_rooms();
    assert!(read_texts(&mut window).contains(&"Rooms: 2".into()));
    assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());

    window.click("Create rooms");
    window.answer_rooms();
    for room in ["Room 1, ", "Room 2, "] {
        node(&mut window.visual, "Group", room);
    }
    assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());

    window.click("More, Breakout rooms");
    window.click("Rooms settings");
    assert!(!nodes(&mut window.visual, "Switch", "").is_empty());
    assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn the_organizer_chooses_managers_and_takes_the_rooms_back(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    let app = window.app.clone();
    let roster = |controller: Option<&str>| {
        let role = |mri: &str, name: &str, role| RosterEntry {
            organizer: role == MeetingRole::Organizer,
            role: Some(role),
            manages_rooms: (controller == Some(mri)).then(|| RaisedHand {
                state_id: "rooms".into(),
                rank: 1,
            }),
            ..person(mri, name)
        };
        CallUpdate::Roster(vec![
            role(ME, "Me", MeetingRole::Organizer),
            role("8:orgid:mara", "Mara Lindqvist", MeetingRole::Presenter),
            role("8:orgid:jonas", "Jonas Ortega", MeetingRole::Attendee),
        ])
    };
    window.apply(roster(None));
    window
        .visual
        .update(|gpui_window, cx| toggle_breakout_panel(&app, gpui_window, cx));
    window.answer_rooms();
    window.click("Create rooms");
    window.answer_rooms();

    window.click("More, Breakout rooms");
    window.click("Rooms settings");
    assert!(nodes(&mut window.visual, "CheckBox", "").is_empty());
    press(
        &mut window.visual,
        "Assign presenters to manage rooms",
        AccessibleAction::Click,
    );
    assert_eq!(nodes(&mut window.visual, "CheckBox", "").len(), 1);
    assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());
    // The tile of the person has the same name, so this one is pressed by its place.
    let mara = window.visual.debug_bounds("rooms-manager-8:orgid:mara");
    (window.visual).simulate_click(mara.expect("a presenter").center(), Modifiers::default());
    collect(&mut window.visual, None);
    window.commands();
    window.click("Save");
    let saved = window
        .commands()
        .into_iter()
        .find_map(|command| match command {
            CallCommand::BreakoutRooms(RoomsRequest::SaveSettings(settings)) => {
                Some(settings.managers())
            }
            _ => None,
        });
    let saved = saved.expect("the settings are sent");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].mri, "8:orgid:mara");
    window.answer_rooms();
    let mut known = None;
    window.change(|call| known = call.model.breakout_board.loaded.clone());
    let known = known.expect("the rooms");

    window.apply(roster(Some("8:orgid:mara")));
    let texts = read_texts(&mut window);
    assert!(
        nodes(&mut window.visual, "Button", "Open Rooms").is_empty(),
        "{texts:?}"
    );
    window.click("Manage rooms");
    assert!(matches!(
        window.commands()[..],
        [CallCommand::ManageBreakoutRooms]
    ));
    let reads_again = |window: &mut CallWindow| {
        assert!(nodes(&mut window.visual, "Button", "Open Rooms").is_empty());
        assert!(matches!(
            window.commands()[..],
            [CallCommand::BreakoutRooms(RoomsRequest::Load)]
        ));
        window.change(|call| {
            let rooms = known.clone();
            call.model.apply(CallUpdate::BreakoutRooms(Ok(rooms)));
        });
        window.button("Open Rooms");
    };
    window.apply(roster(Some(ME)));
    reads_again(&mut window);

    // The manager takes over while the settings are open, and leaves.
    window.click("More, Breakout rooms");
    window.click("Rooms settings");
    window.apply(roster(Some("8:orgid:mara")));
    window.button("Manage rooms");
    window.apply(roster(None));
    reads_again(&mut window);

    window.click("More, Breakout rooms");
    window.click("Rooms settings");
    window.click("Assign presenters to manage rooms");
    window.click("Save");
    assert!(matches!(
        &window.commands()[..],
        [CallCommand::BreakoutRooms(RoomsRequest::SaveSettings(settings))]
            if settings.managers().is_empty()
    ));
    window.answer_rooms();

    // The state of the one before can still be in the roster.
    window.change(|call| {
        let entries = [(ME, 1), ("8:orgid:mara", 2)].map(|(mri, rank)| RosterEntry {
            manages_rooms: Some(RaisedHand {
                state_id: "rooms".into(),
                rank,
            }),
            ..person(mri, mri)
        });
        call.model.apply(CallUpdate::Roster(entries.into()));
        let controller = call.model.breakout_board.controller.as_deref();
        assert_eq!(controller, Some("8:orgid:mara"));
    });
}

#[gpui_kit::test]
fn a_manager_takes_over_before_they_change_rooms(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = organized_meeting();
    call.model.can_end_meeting = false;
    let mut window = CallWindow::open(cx, call, 1700.);
    let app = window.app.clone();
    let me = |controls: bool| {
        CallUpdate::Roster(vec![
            RosterEntry {
                role: Some(MeetingRole::Presenter),
                manages_rooms: controls.then(|| RaisedHand {
                    state_id: "rooms".into(),
                    rank: 1,
                }),
                ..person(ME, "Me")
            },
            person("8:orgid:jonas", "Jonas Ortega"),
        ])
    };
    window.apply(me(false));
    let may_manage = |window: &mut CallWindow| {
        let app = window.app.clone();
        window
            .visual
            .update(|_, cx| app.read(cx).can_manage_breakout_rooms())
    };
    assert!(!may_manage(&mut window));
    window.apply(CallUpdate::BreakoutManagers(vec![ME.into()]));
    assert!(may_manage(&mut window));
    window
        .visual
        .update(|gpui_window, cx| toggle_breakout_panel(&app, gpui_window, cx));
    window.answer_rooms();
    window.visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            state.request_breakout_rooms(RoomsRequest::DeleteAll, cx)
        })
    });
    assert!(
        !window
            .commands()
            .iter()
            .any(|command| matches!(command, CallCommand::BreakoutRooms(RoomsRequest::DeleteAll)))
    );
    window.button("Manage rooms");
    window.apply(me(true));
    window.answer_rooms();
    window.click("Create rooms");
    window.answer_rooms();
    window.click("More, Breakout rooms");
    window.click("Rooms settings");
    assert!(!nodes(&mut window.visual, "Switch", "").is_empty());
    assert!(nodes(&mut window.visual, "Switch", "Assign presenters").is_empty());
}

#[gpui_kit::test]
fn the_last_used_app_stands_first_in_a_meeting(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    cx.executor().allow_parking();
    let mut call = organized_meeting();
    call.model.meeting_chat = Some("demo-chat-meeting-standup".into());
    let mut window = CallWindow::open(cx, call, 1700.);
    let left = |tag: &'static str, window: &mut CallWindow| {
        window.visual.debug_bounds(tag).expect(tag).left()
    };
    let agenda_is_first = |window: &mut CallWindow| {
        left("call-apps/demo-app-agenda", window) < left("call-apps/demo-app-polls", window)
    };
    window.click("Apps");
    assert!(!agenda_is_first(&mut window));
    window.click("Agenda");
    window.click("Apps");
    assert!(agenda_is_first(&mut window));
}

#[gpui_kit::test]
fn an_app_on_offer_asks_before_the_meeting_gets_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    cx.executor().allow_parking();
    let mut call = organized_meeting();
    call.model.meeting_chat = Some("demo-chat-meeting-standup".into());
    let mut window = CallWindow::open(cx, call, 1700.);
    let app = window.app.clone();
    window.visual.update(|_, cx| {
        cx.set_reduce_motion(true);
        app.update(cx, |state, _| {
            state.web_pages = Some(state::app_state::WebViewProfile {
                user_data_folder: Default::default(),
                os_sso: false,
            })
        })
    });
    window.click("Apps");
    let names = |window: &mut CallWindow| {
        let top = |tag: &'static str, window: &mut CallWindow| {
            window.visual.debug_bounds(tag).map(|tile| tile.top())
        };
        let mine = top("call-apps/demo-app-offer-0", window);
        (top("call-apps/demo-app-polls", window), mine)
    };
    assert!(matches!(names(&mut window), (Some(polls), Some(mine)) if polls == mine));
    node(&mut window.visual, "Heading", "Recent");
    node(&mut window.visual, "Heading", "Optimized for meetings");

    window.click("Retro board");
    collect(&mut window.visual, None);
    assert!(nodes(&mut window.visual, "Button", "Workshop timer").is_empty());
    assert_eq!(nodes(&mut window.visual, "Button", "Add").len(), 1);

    let opened = window.visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            let found = state.meeting_apps.offers[1].found.clone();
            let setup = app_base::task_dialog::sdk::TabSetup {
                name: Some("Retro 12".into()),
                entity_id: None,
                content_url: "https://example.com/retro".into(),
                website_url: None,
                remove_url: None,
            };
            state.add_meeting_app_tab("demo-chat-meeting-standup", &found, setup, cx);
            (state.meeting_apps.open.as_ref()).map(|open| open.app.name.clone())
        })
    });
    assert_eq!(opened.as_deref(), Some("Retro 12"));

    let stays_open = window.visual.update(|_, cx| {
        app.update(cx, |state, cx| {
            let open = state.meeting_apps.open.as_ref().expect("an open app");
            let (id, mut listed) = (open.id, open.app.clone());
            listed.id = "tab-of-the-chat".into();
            listed.app.short_description = None;
            state.meeting_apps.found.push(listed);
            state.open_meeting_app("tab-of-the-chat", cx);
            (state.meeting_apps.open.as_ref()).is_some_and(|open| open.id == id)
        })
    });
    assert!(stays_open);
}

#[gpui_kit::test]
fn an_app_of_the_meeting_opens_beside_the_stage(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = organized_meeting();
    call.model.meeting_chat = Some("demo-chat-meeting-standup".into());
    let mut window = CallWindow::open(cx, call, 1700.);
    window.visual.update(|_, cx| cx.set_reduce_motion(true));
    window.click("Apps");
    assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());
    window.click("Polls");
    collect(&mut window.visual, None);
    let opened = |window: &mut CallWindow| {
        let app = window.app.clone();
        (window.visual).update(|_, cx| {
            let state = app.read(cx);
            let name = (state.meeting_apps.open.as_ref()).map(|open| open.app.name.clone());
            (name, state.call.as_ref().unwrap().people_open)
        })
    };
    assert_eq!(opened(&mut window), (Some("Polls".into()), false));
    node(&mut window.visual, "Heading", "Polls");
    assert!(nodes(&mut window.visual, "Button", "Agenda").is_empty());

    let app = window.app.clone();
    (window.visual).update(|_, cx| {
        app.update(cx, |state, cx| {
            let id = state.meeting_apps.open.as_ref().unwrap().id;
            state.open_meeting_app("demo-app-polls", cx);
            assert_eq!(state.meeting_apps.open.as_ref().unwrap().id, id);
        })
    });

    window.click("People: 3, Raised hands (1)");
    assert_eq!(opened(&mut window), (None, true));
    window.change(|call| call.model.meeting_chat = Some("19:general@thread.tacv2".into()));
    assert!(nodes(&mut window.visual, "Button", "Apps").is_empty());
}

#[gpui_kit::test]
fn shared_content_says_who_shares_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let call = sharing_call();
    let label = call.model.sharing_label().unwrap();
    let mut window = CallWindow::open(cx, call, 1700.);
    let texts = read_texts(&mut window);
    assert!(texts.contains(&label), "{texts:?}");
}

#[gpui_kit::test]
fn the_meeting_options_say_what_they_set(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    window.change(|call| {
        let mut dialog = OptionsDialog::loading();
        dialog.loaded(Ok(demo_options()));
        call.options_dialog = Some(dialog);
    });
    node(&mut window.visual, "Dialog", "Meeting options");
    window.button("Who can bypass the lobby, ");
    let microphones = node(&mut window.visual, "Switch", "Allow mic for attendees");
    assert_eq!(microphones["toggled"], "True");

    let first_presenters = "First set \"Who can present\" to \"Only me\"";
    let waiting = "Attendees wait until";
    let mut green_room = |presenters: &str, on: bool| {
        window.change(|call| {
            let options = call.options_dialog.as_mut().and_then(|d| d.draft.as_mut());
            let options = options.expect("the options");
            options.presenters = presenters.into();
            options.green_room = Some(on);
        });
        let texts = read_texts(&mut window);
        let says = |start: &str| texts.iter().any(|text| text.starts_with(start));
        (says(first_presenters), says(waiting))
    };
    assert_eq!(green_room("Everyone", true), (true, false));
    assert_eq!(green_room("OrganizerOnly", false), (false, false));
    assert_eq!(green_room("SpecifiedPeople", true), (false, true));
    let green_room = node(&mut window.visual, "Switch", "Enable green room");
    assert_eq!(green_room["toggled"], "True");
    // Not while the green room is off limits: a switch cannot say that it is disabled.
    assert_eq!(mute_controls(&mut window.visual), Vec::<Value>::new());
}

#[gpui_kit::test]
fn each_copy_button_of_the_meeting_info_says_copied(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = organized_meeting();
    call.meeting_info_open = true;
    call.meeting_info.join_url = Some("https://teams.example/join".into());
    call.meeting_info.meeting_code = Some("123456789".into());
    call.meeting_info.passcode = Some("Xy12".into());
    let mut window = CallWindow::open(cx, call, 1600.);
    for (button, text) in [
        ("Copy, Passcode", "Xy12"),
        ("Copy, Meeting ID", "123 456 789"),
        ("Copy join info", "https://teams.example/join"),
    ] {
        window.click(button);
        let copied = window.visual.read_from_clipboard();
        let copied = copied.and_then(|item| item.text()).unwrap_or_default();
        assert!(copied.contains(text), "{button}: {copied}");
        let said = read_texts(&mut window);
        let times = said.iter().filter(|text| *text == "Copied").count();
        assert_eq!(times, 1, "{button}: {said:?}");
    }
}

#[gpui_kit::test]
fn a_presenter_starts_the_meeting_from_the_green_room(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut window = CallWindow::open(cx, organized_meeting(), 1700.);
    let text = "Start the meeting whenever you're ready.";
    assert!(nodes(&mut window.visual, "Button", "Start meeting").is_empty());

    let mut room = calling::GreenRoom::default();
    let own = "8:orgid:own";
    let waiting = serde_json::json!({
        "meetingCapability": {
            "stagingRoomEnabled": true,
            "meetingLiveState": {"phase": "staging", "seqNum": 0},
        },
        "participants": {own: {"endpoints": {"here": {
            "meetingGroupDetails": {"groups": {"greenGroup": [{"id": "green"}]}},
        }}}},
    });
    room.apply(&waiting, own, "here");
    window.apply(CallUpdate::GreenRoom(room.clone()));
    assert!(read_texts(&mut window).iter().any(|said| said == text));
    window.click("Start meeting");
    assert_eq!(window.commands(), Vec::new(), "Teams asks first");
    let confirm = window
        .visual
        .debug_bounds("meeting-action-confirm")
        .unwrap();
    (window.visual).simulate_click(confirm.center(), Modifiers::default());
    assert_eq!(window.commands(), [CallCommand::StartMeeting]);

    room.start("operation".into(), std::time::Instant::now());
    window.apply(CallUpdate::GreenRoom(room.clone()));
    assert_eq!(window.button("Start meeting")["disabled"], true);
    assert!(
        read_texts(&mut window)
            .iter()
            .any(|said| said == "Starting the meeting")
    );
    let live = serde_json::json!({"meetingCapability": {"meetingLiveState": {"phase": "live", "seqNum": 1}}});
    room.apply(&live, own, "here");
    window.apply(CallUpdate::GreenRoom(room));
    let texts = read_texts(&mut window);
    assert!(
        !texts
            .iter()
            .any(|said| said == text || said == "Starting the meeting")
    );
}

#[gpui_kit::test]
fn the_own_name_can_be_changed_when_the_meeting_allows_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = organized_meeting();
    call.model.view.hide_me = true;
    let mut window = CallWindow::open(cx, call, 1700.);
    let more = "More, You";
    assert!(nodes(&mut window.visual, "Button", more).is_empty());
    window.apply(CallUpdate::Capability(MeetingCapability {
        renaming: true,
        ..Default::default()
    }));

    window.click(more);
    window.click("Edit display name");
    let note = "Your original name will still appear elsewhere";
    let texts = read_texts(&mut window);
    assert!(texts.iter().any(|text| text.starts_with(note)), "{texts:?}");

    window.visual.simulate_input("Annie!");
    collect(&mut window.visual, None);
    assert_eq!(window.button("Save")["disabled"], true);
    window.visual.simulate_keystrokes("enter");
    assert_eq!(window.commands(), Vec::new());

    window.visual.simulate_keystrokes("backspace");
    collect(&mut window.visual, None);
    window.click("Save");
    assert_eq!(window.commands(), [CallCommand::RenameSelf("Annie".into())]);
    assert!(nodes(&mut window.visual, "Button", "Save").is_empty());

    assert!(window.visual.debug_bounds(EDITED_MARK).is_none());
    window.apply(CallUpdate::Roster(vec![RosterEntry {
        renamed: Some("Annie".into()),
        ..person(ME, "Me")
    }]));
    node(&mut window.visual, "Group", "Annie (You) (Edited)");
    assert!(window.visual.debug_bounds(EDITED_MARK).is_some());
}

#[gpui_kit::test]
fn a_meeting_with_changeable_names_says_so_until_it_is_closed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let mut call = organized_meeting();
    call.people_open = false;
    let mut window = CallWindow::open(cx, call, 1700.);
    window.apply(CallUpdate::Capability(MeetingCapability {
        renaming: true,
        ..Default::default()
    }));
    change(&mut window.visual, &window.app, |state, cx| {
        state.check_meeting_alerts(Instant::now(), cx);
    });
    let text = "People can change their display name - \
                Before sharing any info, make sure to check everyone's identity.";
    let texts = read_texts(&mut window);
    assert!(texts.iter().any(|read| read == text), "{texts:?}");
    window.button("Learn more");
    window.click("Close");
    assert!(!read_texts(&mut window).iter().any(|read| read == text));
}
