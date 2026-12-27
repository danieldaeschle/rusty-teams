//! The recording notice in the real drive loop: what the microphone does before and after it.
use super::recovery_drive::{MeetingTab, demo_engine, demo_meeting, demo_options, endpoint};
use super::*;
use serde_json::json;

const OWN_MRI: &str = "8:orgid:local";

enum Step {
    Command(CallCommand),
    /// The second command waits while the call loop answers the first one.
    Together(Vec<CallCommand>),
    Teams(&'static str, serde_json::Value),
    /// Arrives from Teams while it answers the next consent.
    DuringAnswer(Vec<Step>),
    /// Waits until the notice is `asked` for, then checks the microphone.
    Mic {
        asked: bool,
        on: bool,
    },
    /// Checks the microphone once all these events are handled.
    MicAfter([Event; 3]),
    /// Waits until the microphone is on.
    MicOn,
    /// Waits until the accepted notice no longer holds the microphone back.
    Settled,
    /// The connection to Teams comes back at a new address.
    Reconnected,
    /// Waits until the call has handled the reconnect.
    MicForgotten,
    /// Waits until Teams was asked twice for the roster and sent none.
    NoRosterCame,
}

use Step::{
    Command, DuringAnswer, Mic, MicAfter, MicForgotten, MicOn, NoRosterCame, Reconnected, Settled,
    Teams, Together,
};

fn unmute() -> Step {
    Command(CallCommand::Mute(MuteCommand::Unmute))
}

fn consent(required: bool) -> Step {
    Teams("conversationUpdate", consent_details(required))
}

fn consent_details(required: bool) -> serde_json::Value {
    json!({"meetingDetails": recording_consent(required)})
}

fn recording_consent(required: bool) -> serde_json::Value {
    json!({"recordingConsentDetails": {
        "explicitRecordingConsentEnabled": true, "consentActivelyRequired": required
    }})
}

fn organizer_mutes() -> Step {
    Teams("rosterUpdate", roster_with_organizer_mute())
}

fn roster_with_organizer_mute() -> serde_json::Value {
    json!({"type": "Delta", "sequenceNumber": 9, "participants": {OWN_MRI: {
        "state": "active",
    "endpoints": {"ep": {"call": {"mediaStreams": [{"type": "audio", "serverMuted": true}]}}}
    }}})
}

fn attendee_microphones_off() -> Step {
    Teams(
        "conversationUpdate",
        json!({"meetingDetails": {"meetingCapability": {"attendeeRestrictions": "DisableAudio"}}}),
    )
}

/// What Teams publishes about the own role and microphone, for example that it is blocked.
fn own_microphone_rights(role: &str, published: Option<&str>) -> Step {
    let states: Vec<_> = published
        .map(|state| json!({"stateType": state, "stateId": "s-1", "typeRank": 1}))
        .into_iter()
        .collect();
    let body = json!({"type": "Delta", "sequenceNumber": 9, "participants": {OWN_MRI: {
        "state": "active", "meetingRole": role, "publishedStates": states,
        "endpoints": {"ep": {"call": {"mediaStreams": [{"type": "audio", "serverMuted": false}]}}}
    }}});
    Teams("rosterUpdate", body)
}

fn callback(s: &setup::DriveState, name: &str, body: &serde_json::Value) -> TrouterCallback {
    TrouterCallback {
        request_id: 1,
        content_encoding: None,
        path: format!("callAgent/{}/1/conversation/{name}/", s.links.call_id()),
        body: body.to_string(),
    }
}

fn recorded(timeline: &Timeline, detail: &str) -> bool {
    timeline
        .entries()
        .iter()
        .any(|entry| entry.detail == detail)
}

/// Joins a demo meeting, runs the steps and hangs up. Returns the timeline of the consent.
async fn run(join_details: serde_json::Value, steps: Vec<Step>) -> Vec<String> {
    run_call(join_details, steps).await.0
}

/// Like `run`, with each state of the microphone the call reported.
async fn run_call(join_details: serde_json::Value, steps: Vec<Step>) -> (Vec<String>, Vec<bool>) {
    run_tab(Arc::new(MeetingTab::with_details(join_details)), steps).await
}

async fn run_tab(tab: Arc<MeetingTab>, steps: Vec<Step>) -> (Vec<String>, Vec<bool>) {
    let during_consent = tab.during_consent.clone();
    let (engine, _events, _stop) = demo_engine(tab).await;
    let (mut handle, mut control) = crate::control::call_channel();
    let (callbacks, received) = mpsc::unbounded_channel();
    let mut received = Some(received);
    let mut steps = steps.into_iter().peekable();
    let mut finished = false;
    let timeline = Timeline::new(false);
    let before_tick = |s: &mut setup::DriveState, _: &CallState, control: &mut CallControl| {
        if let Some(received) = received.take() {
            s.callbacks = received;
        }
        if finished {
            return;
        }
        let on = s.track.enabled();
        assert!(!(on && s.muted), "muted, but the microphone is sent");
        // A check wakes nothing, so go on until a step gives the call something to do. The next
        // step waits until the call loop took it, whatever else wakes the loop meanwhile.
        while s.callbacks.is_empty() && !control.has_waiting() && !finished {
            match steps.peek() {
                Some(Mic { asked, .. }) if s.consent.is_pending() != *asked => return,
                Some(MicOn) if !on => return,
                Some(NoRosterCame) if !recorded(&timeline, "no roster snapshot") => return,
                Some(Settled) if s.consent == ConsentGate::Restoring => return,
                Some(MicForgotten) if s.consent != (ConsentGate::Asked { mic_wanted: false }) => {
                    return;
                }
                _ => {}
            }
            match steps.next() {
                Some(Mic { on: expected, .. }) => assert_eq!(on, expected),
                Some(MicAfter(events)) => {
                    assert_eq!(on, Expected::after(&events).on, "{events:?}");
                }
                Some(MicOn | Settled | NoRosterCame | MicForgotten) => {}
                Some(Reconnected) => {
                    engine.inner.announce_endpoint(endpoint("after"));
                }
                Some(Command(command)) => {
                    handle.commands.send(command).unwrap();
                    return;
                }
                Some(Together(commands)) => {
                    finished = commands.contains(&CallCommand::Hangup);
                    for command in commands {
                        handle.commands.send(command).unwrap();
                    }
                    return;
                }
                Some(Teams(name, body)) => {
                    callbacks.send(callback(s, name, &body)).unwrap();
                }
                Some(DuringAnswer(steps)) => {
                    let arrivals: Vec<_> = steps
                        .iter()
                        .map(|step| match step {
                            Teams(name, body) => callback(s, name, body),
                            _ => unreachable!("only Teams sends something here"),
                        })
                        .collect();
                    let callbacks = callbacks.clone();
                    *during_consent.lock().unwrap() = Some(Box::new(move || {
                        for arrival in arrivals {
                            callbacks.send(arrival).unwrap();
                        }
                    }));
                }
                None => {
                    finished = true;
                    handle.commands.send(CallCommand::Hangup).unwrap();
                }
            }
        }
    };
    let mut live = Live::default();
    let options = demo_options();
    let recording = Arc::default();
    let mut state = CallState::Connecting;
    let mut report = CallReport::default();
    // Boxed: the call loop is too large for the stack of a test thread.
    let call = Box::pin(drive(
        &engine.inner,
        &options,
        &timeline,
        &recording,
        demo_meeting(),
        &mut live,
        &mut control,
        &mut state,
        &mut report,
        before_tick,
    ));
    // All calls of a test run share native WebRTC threads, which can stand still for half a minute
    // on a busy machine. This only ends a call that hangs for good.
    let result = timeout(Duration::from_secs(150), call).await;
    live.peers.iter().for_each(PeerConnection::close);
    assert!(matches!(result, Ok(Ok(()))) && finished, "{result:?}");
    let log = timeline
        .entries()
        .into_iter()
        .filter(|entry| entry.label == "recording consent")
        .map(|entry| entry.detail)
        .collect();
    let mut on = Vec::new();
    while let Ok(update) = handle.updates.try_recv() {
        if let CallUpdate::Muted(muted) = update {
            on.push(!muted);
        }
    }
    (log, on)
}

#[tokio::test]
async fn accepting_the_notice_brings_the_microphone_back() {
    let tab = Arc::new(MeetingTab::with_details(json!(null)));
    let (log, _) = run_tab(
        tab.clone(),
        vec![
            unmute(),
            MicOn,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: true,
            },
        ],
    )
    .await;
    assert_eq!(
        log,
        [
            "required, microphone muted until accepted",
            "accepted, microphone comes back",
            "microphone unmuted"
        ]
    );
    assert!(tab.heard_unmute().await);
}

#[tokio::test]
async fn the_microphone_chosen_before_joining_a_recorded_meeting_starts_after_accepting() {
    run(
        recording_consent(true),
        vec![
            Mic {
                asked: true,
                on: false,
            },
            unmute(),
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: true,
            },
        ],
    )
    .await;
}

#[tokio::test]
async fn a_microphone_muted_by_the_user_or_the_organizer_stays_muted() {
    let mute = || Command(CallCommand::Mute(MuteCommand::Mute));
    for muted_by in [mute, organizer_mutes] {
        run(
            json!(null),
            vec![
                unmute(),
                MicOn,
                consent(true),
                Mic {
                    asked: true,
                    on: false,
                },
                muted_by(),
                Command(CallCommand::ConsentToRecording),
                Mic {
                    asked: false,
                    on: false,
                },
            ],
        )
        .await;
    }
}

#[tokio::test]
async fn a_recording_without_required_consent_leaves_the_microphone_on() {
    let log = run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(false),
            Mic {
                asked: false,
                on: true,
            },
        ],
    )
    .await;
    assert!(log.is_empty());
}

#[tokio::test]
async fn the_microphone_does_not_open_by_itself_when_teams_stops_asking() {
    let log = run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            consent(false),
            Mic {
                asked: false,
                on: false,
            },
            unmute(),
            MicOn,
        ],
    )
    .await;
    assert_eq!(log[1..], ["no longer required, microphone stays muted"]);
}

#[tokio::test]
async fn teams_confirming_the_accepted_notice_leaves_the_microphone_on() {
    run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(true),
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: true,
            },
            consent(false),
            Mic {
                asked: false,
                on: true,
            },
        ],
    )
    .await;
}

#[tokio::test]
async fn a_microphone_that_stayed_on_after_a_reconnect_comes_back_too() {
    let mut tab = MeetingTab::with_details(json!(null));
    tab.missed_roster = Some(json!(null));
    run_tab(
        Arc::new(tab),
        vec![
            unmute(),
            MicOn,
            Reconnected,
            NoRosterCame,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            Command(CallCommand::ConsentToRecording),
            MicOn,
        ],
    )
    .await;
}

#[tokio::test]
async fn an_organizer_mute_wins_over_the_microphone_chosen_before_joining() {
    let (log, _) = run_call(
        recording_consent(true),
        vec![
            Mic {
                asked: true,
                on: false,
            },
            organizer_mutes(),
            unmute(),
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: false,
            },
            unmute(),
            MicOn,
        ],
    )
    .await;
    assert_eq!(
        log[1..],
        [
            "accepted, microphone comes back",
            "microphone stays muted after all"
        ]
    );
}

#[tokio::test]
async fn only_a_microphone_the_organizer_does_not_allow_stays_muted() {
    const BLOCKED: Option<&str> = Some("attendeeAudioRestricted");
    const RELEASED: Option<&str> = Some("attendeeModalitiesUnrestricted");
    for (all_off, role, published, on) in [
        (true, "attendee", None, false),
        (true, "unknown", None, false),
        (true, "attendee", RELEASED, true),
        (true, "presenter", None, true),
        (true, "organizer", None, true),
        (false, "attendee", None, true),
        (false, "attendee", BLOCKED, false),
    ] {
        let mut steps = vec![
            unmute(),
            MicOn,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            own_microphone_rights(role, published),
        ];
        steps.extend(all_off.then(attendee_microphones_off));
        steps.extend([
            Command(CallCommand::ConsentToRecording),
            Settled,
            Mic { asked: false, on },
        ]);
        let log = run(json!(null), steps).await;
        let result = if on {
            "microphone unmuted"
        } else {
            "microphone stays muted after all"
        };
        assert_eq!(log[2], result, "{all_off} {role} {published:?}");
    }
}

#[tokio::test]
async fn a_call_without_audio_stays_silent_after_accepting() {
    let log = run(
        json!(null),
        vec![
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            Command(CallCommand::DisableAudio),
            unmute(),
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: false,
            },
        ],
    )
    .await;
    assert_eq!(
        log[1..],
        [
            "accepted, microphone comes back",
            "microphone stays muted after all"
        ]
    );
}

#[tokio::test]
async fn a_double_click_accepts_the_notice_once() {
    let log = run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            Together(vec![
                CallCommand::ConsentToRecording,
                CallCommand::ConsentToRecording,
            ]),
            MicOn,
        ],
    )
    .await;
    assert_eq!(
        log[1..],
        ["accepted, microphone comes back", "microphone unmuted"]
    );
}

#[tokio::test]
async fn an_organizer_mute_during_the_answer_to_teams_wins() {
    let log = run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            DuringAnswer(vec![organizer_mutes()]),
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: false,
            },
        ],
    )
    .await;
    assert_eq!(log[1..], ["accepted, microphone comes back"]);
}

#[tokio::test]
async fn what_silences_the_call_during_the_answer_to_teams_keeps_the_microphone_off() {
    for silencing in [
        CallCommand::Mute(MuteCommand::Mute),
        CallCommand::DisableAudio,
        CallCommand::Hold(true),
        CallCommand::HoldForSwitch,
        CallCommand::Hangup,
    ] {
        let tab = Arc::new(MeetingTab::with_details(json!(null)));
        let (_, on) = run_tab(
            tab.clone(),
            vec![
                consent(true),
                Mic {
                    asked: true,
                    on: false,
                },
                Together(vec![
                    CallCommand::Mute(MuteCommand::Unmute),
                    CallCommand::ConsentToRecording,
                    silencing.clone(),
                ]),
                Mic {
                    asked: false,
                    on: false,
                },
                Settled,
                Mic {
                    asked: false,
                    on: false,
                },
            ],
        )
        .await;
        assert!(!on.contains(&true), "{silencing:?}: {on:?}");
        assert!(
            !tab.heard_unmute().await,
            "{silencing:?}: Teams got an unmute"
        );
    }
}

/// The organizer may have muted the user meanwhile, also when Teams sends no roster.
#[tokio::test]
async fn after_a_reconnect_during_the_notice_only_the_user_turns_the_microphone_on() {
    for missed_roster in [json!(null), roster_with_organizer_mute()] {
        let mut tab = MeetingTab::with_details(json!(null));
        tab.missed_roster = Some(missed_roster);
        let (log, _) = run_tab(
            Arc::new(tab),
            vec![
                unmute(),
                MicOn,
                consent(true),
                Mic {
                    asked: true,
                    on: false,
                },
                Reconnected,
                MicForgotten,
                Command(CallCommand::ConsentToRecording),
                Settled,
                Mic {
                    asked: false,
                    on: false,
                },
                unmute(),
                MicOn,
            ],
        )
        .await;
        assert_eq!(log[1..], ["accepted, microphone stays muted"]);
    }
}

/// What can happen around the accepted notice.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Accept,
    Mute,
    Unmute,
    OrganizerMute,
    Hold,
    Reconnect,
    Withdraw,
}

impl Event {
    const AROUND_ACCEPT: [Event; 6] = [
        Event::Mute,
        Event::Unmute,
        Event::OrganizerMute,
        Event::Hold,
        Event::Reconnect,
        Event::Withdraw,
    ];

    /// Accepting comes before, between or after each pair of other events.
    fn orders() -> Vec<[Event; 3]> {
        let mut orders = Vec::new();
        for first in Event::AROUND_ACCEPT {
            for second in Event::AROUND_ACCEPT {
                if first != second {
                    orders.push([Event::Accept, first, second]);
                    orders.push([first, Event::Accept, second]);
                    orders.push([first, second, Event::Accept]);
                }
            }
        }
        orders
    }

    fn steps(self) -> Vec<Step> {
        match self {
            Event::Accept => vec![Command(CallCommand::ConsentToRecording), Settled],
            Event::Mute => vec![Command(CallCommand::Mute(MuteCommand::Mute))],
            Event::Unmute => vec![unmute()],
            Event::OrganizerMute => vec![organizer_mutes()],
            Event::Hold => vec![Command(CallCommand::Hold(true))],
            Event::Reconnect => vec![Reconnected, NoRosterCame],
            Event::Withdraw => vec![consent(false)],
        }
    }
}

/// The rules for the microphone, told without the call: it was on when the notice came.
struct Expected {
    asked: bool,
    wanted: bool,
    on: bool,
    held: bool,
    organizer_muted: bool,
}

impl Expected {
    fn after(events: &[Event]) -> Self {
        let mut mic = Expected {
            asked: true,
            wanted: true,
            on: false,
            held: false,
            organizer_muted: false,
        };
        events.iter().for_each(|event| mic.apply(*event));
        mic
    }

    fn apply(&mut self, event: Event) {
        match event {
            Event::Accept if self.asked => {
                self.asked = false;
                self.on = self.wanted && !self.held && !self.organizer_muted;
            }
            Event::Accept => {}
            Event::Unmute if self.held => {}
            Event::Unmute if self.asked => self.wanted = true,
            Event::Unmute => self.on = true,
            Event::Mute => self.silence(),
            Event::OrganizerMute => {
                self.organizer_muted = true;
                self.silence();
            }
            Event::Hold => {
                self.held = true;
                self.on = false;
            }
            Event::Reconnect => self.wanted = false,
            Event::Withdraw => self.asked = false,
        }
    }

    fn silence(&mut self) {
        self.wanted = false;
        self.on = false;
    }
}

#[tokio::test]
async fn the_microphone_follows_the_rules_in_every_order_of_events() {
    let mut orders = Event::orders();
    // A reconnect takes seconds, so these run together. Too many calls at once time out.
    orders.sort_by_key(|events| events.contains(&Event::Reconnect));
    for orders in orders.chunks(10) {
        futures_util::future::join_all(orders.iter().copied().map(check_order)).await;
    }
}

async fn check_order(events: [Event; 3]) {
    let mut tab = MeetingTab::with_details(json!(null));
    tab.missed_roster = Some(json!(null));
    let mut steps = vec![
        unmute(),
        MicOn,
        consent(true),
        Mic {
            asked: true,
            on: false,
        },
    ];
    steps.extend(events.iter().flat_map(|event| event.steps()));
    steps.extend([Settled, MicAfter(events)]);
    run_tab(Arc::new(tab), steps).await;
}

/// Whether Teams lists the consent of the user.
fn own_consent(listed: bool) -> Step {
    own_microphone_rights("presenter", listed.then_some("consentToRecording"))
}

#[tokio::test]
async fn a_second_recording_leaves_the_microphone_on_until_teams_drops_the_consent() {
    let mic = |asked, on| Mic { asked, on };
    let log = run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(true),
            mic(true, false),
            Command(CallCommand::ConsentToRecording),
            Settled,
            mic(false, true),
            own_consent(true),
            consent(false),
            consent(true),
            mic(false, true),
            own_consent(false),
            mic(true, false),
        ],
    )
    .await;
    assert_eq!(
        log,
        [
            "required, microphone muted until accepted",
            "accepted, microphone comes back",
            "microphone unmuted",
            "required, microphone muted until accepted",
        ]
    );
}

#[tokio::test]
async fn a_consent_on_another_device_closes_the_notice_and_leaves_the_microphone_off() {
    let log = run(
        json!(null),
        vec![
            unmute(),
            MicOn,
            consent(true),
            Mic {
                asked: true,
                on: false,
            },
            own_consent(true),
            Mic {
                asked: false,
                on: false,
            },
            // Too late: there is nothing to accept any more.
            Command(CallCommand::ConsentToRecording),
            Mic {
                asked: false,
                on: false,
            },
        ],
    )
    .await;
    assert_eq!(
        log,
        [
            "required, microphone muted until accepted",
            "no longer required, microphone stays muted"
        ]
    );
}
