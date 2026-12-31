//! Exercise the real drive loop and SDP stack. Only the Teams tab and transport
//! state notifications are scripted; no account, camera or microphone is used.
use super::*;
use chatsvc::{Liveness, TrouterEndpoint};
use serde_json::{Value, json};
use session::{App, BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};

const LEG: &str = "https://teams.microsoft.com/original";
const NEXT_LEG: &str = "https://teams.microsoft.com/successor";
const NEW_CONTROL: &str = "https://teams.microsoft.com/new-control";
const NOTIFY: &str = "https://teams.microsoft.com/notify";
const PUBLISH: &str = "https://teams.microsoft.com/publish";
const OFFER: &str = "https://teams.microsoft.com/offer";
const ENDPOINT_STATE: &str = "https://teams.microsoft.com/endpoint-state";
const LEAVE: &str = "https://teams.microsoft.com/leave";
const CONTENT_SHARE: &str = "https://teams.microsoft.com/content-share";

struct GatedMd {
    request_id: u32,
    status: u16,
    body: Value,
    release: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
pub(super) struct MeetingTab {
    preview: bool,
    requests: Arc<std::sync::Mutex<Vec<String>>>,
    missed_mute: bool,
    gated_md: Vec<Arc<GatedMd>>,
    /// Every answer to a description from this request ID on gets lost.
    lost_md_from: Option<u64>,
    /// The new description link in the response to a media answer.
    answer_md_link: Option<&'static str>,
    /// Our offers for the running peer never get a response. The final hangup waits for one.
    stuck_offers: bool,
    /// The server refuses the first of these offers.
    first_offer_fails: bool,
    /// Teams refuses the first change of the own endpoint state.
    first_entry_fails: bool,
    /// `meetingDetails` of the join answer.
    meeting_details: serde_json::Value,
    /// Runs once while Teams answers the recording consent.
    pub(super) during_consent: DuringConsent,
    /// The roster Teams sends after the address of the app changed.
    pub(super) missed_roster: Option<serde_json::Value>,
    /// Who is in the meeting besides `gone` when the user joins.
    present: serde_json::Map<String, serde_json::Value>,
    /// Set by a scenario when the callback address of the app changes.
    address_changes: Arc<AtomicBool>,
    /// Teams' answer to joining shared content. Without one it refuses.
    content_share: Option<serde_json::Value>,
}

pub(super) type DuringConsent = Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>;

impl MeetingTab {
    pub(super) fn with_details(meeting_details: serde_json::Value) -> Self {
        Self {
            meeting_details,
            ..Default::default()
        }
    }

    /// Whether the call told Teams that the microphone is on. It tells Teams in the background.
    pub(super) async fn heard_unmute(&self) -> bool {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .any(|r| r.contains(ENDPOINT_STATE) && r.contains(r#"isMuted\":false"#))
    }
}

impl Transport for MeetingTab {
    fn check(&self) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
        let requests = self.requests.clone();
        let preview = self.preview;
        let missed_mute = self.missed_mute;
        let gated_md = self.gated_md.clone();
        let lost_md_from = self.lost_md_from;
        let answer_md_link = self.answer_md_link;
        let stuck_offers = self.stuck_offers;
        let mut first_offer_fails = self.first_offer_fails;
        let mut first_entry_fails = self.first_entry_fails;
        let meeting_details = self.meeting_details.clone();
        let during_consent = self.during_consent.clone();
        let missed_roster = self.missed_roster.clone();
        let mut present = self.present.clone();
        present.insert("gone".into(), json!({"state":"active"}));
        let content_share = self.content_share.clone();
        Box::pin(async move {
            let TabChannel {
                control,
                mut commands,
                ..
            } = TabChannel::new(false);
            tokio::spawn(async move {
                let mut snapshots = 0;
                let mut stuck = Vec::new();
                while let Some(command) = commands.recv().await {
                    let script = command.params["expression"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    requests.lock().unwrap().push(script.clone());
                    if stuck_offers && script.contains(OFFER) {
                        stuck.push(command);
                        continue;
                    }
                    if script.contains(OFFER) && std::mem::take(&mut first_offer_fails) {
                        command.respond(Ok(json!({
                            "result": {"value": {"results": [{"status": 500, "body": {}}]}}
                        })));
                        continue;
                    }
                    if script.contains(ENDPOINT_STATE) && std::mem::take(&mut first_entry_fails) {
                        command.respond(Ok(json!({
                            "result": {"value": {"results": [{"status": 403, "body": {"subCode": 23009}}]}}
                        })));
                        continue;
                    }
                    if script.contains(CONTENT_SHARE) {
                        let answer = content_share.as_ref().map_or_else(
                            || json!({"status": 404, "body": {}}),
                            |body| json!({"status": 200, "body": body}),
                        );
                        command.respond(Ok(json!({"result": {"value": {"results": [answer]}}})));
                        continue;
                    }
                    let request_id = update_md_bodies(std::slice::from_ref(&script))
                        .first()
                        .and_then(|body| {
                            body["UpdateMediaDescriptions"]["mediaDescriptions"]["requestId"]
                                .as_u64()
                        });
                    if script.contains(UPDATE_MD)
                        && let Some(gated) = gated_md
                            .iter()
                            .find(|gated| request_id == Some(u64::from(gated.request_id)))
                    {
                        let gated = gated.clone();
                        tokio::spawn(async move {
                            gated.release.notified().await;
                            command.respond(Ok(json!({
                                "result": {"value": {"results": [{"status": gated.status, "body": gated.body}]}}
                            })));
                        });
                        continue;
                    }
                    if let Some(first) = lost_md_from
                        && script.contains(UPDATE_MD)
                        && update_md_bodies(std::slice::from_ref(&script))
                            .iter()
                            .any(|body| {
                                body["UpdateMediaDescriptions"]["mediaDescriptions"]["requestId"]
                                    .as_u64()
                                    .is_some_and(|id| id >= first)
                            })
                    {
                        command.respond(Ok(json!({
                            "result": {"value": {"results": [{"status": 500, "body": {}}]}}
                        })));
                        continue;
                    }
                    let body = if script.contains("/trap/tokens") {
                        json!({"tokens":[{"username":"demo","password":"demo"}],"expires":3600})
                    } else if let Some(link) =
                        answer_md_link.filter(|_| script.contains(MEDIA_ANSWER))
                    {
                        json!({"links": {"updateMediaDescriptions": link}})
                    } else if script.contains("/epconv") {
                        json!({
                            "conversationController":"https://teams.microsoft.com/join",
                            "links":{"notificationLinks":NOTIFY,"updateEndpointState":ENDPOINT_STATE,"leave":LEAVE,"publishState":PUBLISH},
                            "meetingDetails":meeting_details,
                            "roster":{"sequenceNumber":1,"participants":present}
                        })
                    } else if preview && script.contains(NOTIFY) {
                        json!({"roster":{"sequenceNumber":3,"participants":{
                            "a":{"state":"active","details":{"displayName":"Ana"}},
                            "b":{"state":"active"}, "c":{"state":"active"}
                        }}})
                    } else if script.contains(NOTIFY) {
                        snapshots += 1;
                        if let Some(roster) = &missed_roster {
                            json!({"roster":roster})
                        } else if missed_mute && snapshots <= 2 {
                            json!({})
                        } else if missed_mute {
                            json!({"roster":{"type":"Delta","sequenceNumber":3,"participants":{
                                "gone":{"state":"active","endpoints":{"ep":{
                                    "call":{}, "endpointState":{"state":{"isMuted":true}}
                                }}}
                            }}})
                        } else {
                            json!({"roster":{"type":"Delta","sequenceNumber":snapshots+1,
                            "participants":{format!("joined-{snapshots}"):{"state":"active"}}}})
                        }
                    } else {
                        json!({})
                    };
                    if script.contains("consentToRecording")
                        && let Some(run) = during_consent.lock().unwrap().take()
                    {
                        run();
                    }
                    command.respond(Ok(
                        json!({"result":{"value":{"results":[{"status":200,"body":body}]}}}),
                    ));
                }
            });
            Ok(Some((control, None)))
        })
    }

    fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
        unreachable!()
    }

    fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
        unreachable!()
    }
}

pub(super) fn endpoint(route: &str) -> TrouterEndpoint {
    TrouterEndpoint {
        endpoint_id: "demo".into(),
        trouter_uri: format!("https://example.test/{route}/unifiedPresenceService"),
    }
}

fn queue_connections(peer: &mut PeerSession, states: &[PeerConnectionState]) {
    let (sender, receiver) = mpsc::unbounded_channel();
    peer.events = receiver;
    for &state in states {
        peer.scripted_state = Some(state);
        sender.send(PeerEvent::Connection(state)).unwrap();
    }
}

fn queue_answer(
    callbacks: &mut mpsc::UnboundedReceiver<TrouterCallback>,
    call_id: &str,
    next: &NextPeer,
) -> String {
    // Echo the negotiated codecs without the sender's own stream IDs or
    // candidates. The test controls which peer connects first.
    let answer = next
        .offered
        .as_ref()
        .unwrap()
        .signaled
        .sdp
        .lines()
        .filter(|line| {
            !line.starts_with("a=msid:")
                && !line.starts_with("a=ssrc")
                && !line.starts_with("a=x-ssrc-range:")
        })
        .map(|line| format!("{line}\r\n"))
        .collect::<String>()
        .replace("setup:actpass", "setup:active")
        .replace("a=recvonly", "a=inactive");
    let (tx, rx) = mpsc::unbounded_channel();
    *callbacks = rx;
    tx.send(TrouterCallback {
        request_id: 1,
        content_encoding: None,
        path: format!(
            "callAgent/{call_id}/{}/call/mediaAnswer/",
            next.reply_tags[0]
        ),
        body: json!({"mediaAnswer":{"mediaContent":{"blob":answer,"fromMixer":true},
            "links":if next.recovery {json!({"callLeg":NEXT_LEG})} else {json!({})}}})
        .to_string(),
    })
    .unwrap();
    if !next.recovery {
        return answer;
    }
    // A superseded answer on this same peer must not consume the live tag.
    tx.send(TrouterCallback {
        request_id: 4,
        content_encoding: None,
        path: format!("callAgent/{call_id}/obsolete/call/mediaAcknowledgement/"),
        body: json!({"mediaAcknowledgement":{"links":{"callLeg":OFFER}}}).to_string(),
    })
    .unwrap();
    tx.send(TrouterCallback {
        request_id: 2,
        content_encoding: None,
        path: format!("callAgent/{call_id}/live/call/mediaAcknowledgement/"),
        body: json!({"mediaAcknowledgement":{"links":{"mediaRenegotiation":NEW_CONTROL}}})
            .to_string(),
    })
    .unwrap();
    answer
}

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    ParkedShareSound,
    DirectStopShare,
    Escalate,
    MissedMute,
    Promote,
    RecoveredBeforeOffer,
    LateReplacement,
    OriginalRecovered,
    ReplacementFailed,
    Timeout,
}

#[tokio::test]
async fn banner_roster_uses_only_the_running_owner_and_leaves_after_prejoin() {
    let tab = Arc::new(MeetingTab::default());
    let (engine, _events, _stop) = demo_engine(tab.clone()).await;
    let Plan::Outgoing(CallSpec::Meeting(mut target)) = demo_meeting() else {
        unreachable!()
    };
    target.message_id = Some("4321".into());
    let owner = "https://teams.microsoft.com/epconv/running";
    let (updates, mut banner) = tokio::sync::watch::channel(Arc::default());
    let follow = engine.watch_attendance(
        &target,
        crate::call::prejoin::RosterSource::Banner(owner.into(), tokio::sync::watch::channel(()).0),
        updates,
        |_| {},
    );
    let check = async {
        banner.changed().await.unwrap();
        let prejoin = banner.clone();
        drop(banner);
        assert_eq!(prejoin.borrow().count, 1);
        assert!(
            !tab.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.contains(LEAVE))
        );
        drop(prejoin);
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(follow, check);
    })
    .await
    .unwrap();
    let requests = tab.requests.lock().unwrap();
    let posts: Vec<_> = requests.iter().filter(|r| r.contains("/epconv")).collect();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains(owner) && posts[0].contains("4321"));
    assert!(!posts[0].contains("callInvitation"));
    assert_eq!(requests.iter().filter(|r| r.contains(LEAVE)).count(), 1);
}

#[tokio::test]
async fn banner_roster_never_falls_back_to_creating_a_conversation() {
    let tab = Arc::new(MeetingTab::default());
    let (engine, _events, _stop) = demo_engine(tab.clone()).await;
    let Plan::Outgoing(CallSpec::Meeting(target)) = demo_meeting() else {
        unreachable!()
    };
    let owner = "https://teams.microsoft.com/conv/stale-owner";
    let (updates, _banner) = tokio::sync::watch::channel(Arc::default());
    let (permit, prejoin) = tokio::sync::watch::channel(());
    drop(prejoin);
    tokio::time::timeout(
        Duration::from_secs(5),
        engine.watch_attendance(
            &target,
            crate::call::prejoin::RosterSource::Banner(owner.into(), permit),
            updates,
            |_| {},
        ),
    )
    .await
    .unwrap();
    let requests = tab.requests.lock().unwrap();
    assert!(requests.iter().any(|r| r.contains(owner)));
    assert!(!requests.iter().any(|r| r.contains("/epconv")));
}

#[tokio::test]
async fn banner_roster_can_recover_a_failed_owner_during_explicit_prejoin() {
    let tab = Arc::new(MeetingTab::default());
    let (engine, _events, _stop) = demo_engine(tab.clone()).await;
    let Plan::Outgoing(CallSpec::Meeting(target)) = demo_meeting() else {
        unreachable!()
    };
    let owner = "https://teams.microsoft.com/conv/stale-owner";
    let (permit, _prejoin) = tokio::sync::watch::channel(());
    let (updates, mut attendance) = tokio::sync::watch::channel(Arc::default());
    let follow = engine.watch_attendance(
        &target,
        crate::call::prejoin::RosterSource::Banner(owner.into(), permit),
        updates,
        |_| {},
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(follow, async {
            attendance.changed().await.unwrap();
            assert_eq!(attendance.borrow().count, 1);
            drop(attendance);
        });
    })
    .await
    .unwrap();
    let requests = tab.requests.lock().unwrap();
    assert!(requests.iter().any(|r| r.contains(owner)));
    assert_eq!(requests.iter().filter(|r| r.contains("/epconv")).count(), 1);
}

#[tokio::test]
async fn prejoin_reconnect_refreshes_attendance_on_the_same_subscription() {
    let tab = Arc::new(MeetingTab {
        preview: true,
        ..Default::default()
    });
    let session = Session::with_transport(
        tab.clone(),
        SessionConfig {
            native_http: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (engine, _events, _stop) = CallEngine::with_endpoint(
        session.clone(),
        session,
        EngineConfig::default(),
        crate::signaling::SelfIdentity {
            object_id: "local".into(),
            display_name: "Demo".into(),
        },
        endpoint("before"),
        Liveness::default(),
        None,
        crate::signaling::EPCONV_URL,
    );
    let target = MeetingTarget {
        thread_id: "demo".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    };
    let (updates, mut attendance) = tokio::sync::watch::channel(Arc::default());
    let follow = engine.watch_attendance(
        &target,
        crate::call::prejoin::RosterSource::Prejoin(None),
        updates,
        |_| {},
    );
    let check = async {
        attendance.changed().await.unwrap();
        assert_eq!(attendance.borrow().count, 1);
        engine.inner.announce_endpoint(endpoint("after"));
        attendance.changed().await.unwrap();
        assert_eq!(attendance.borrow().count, 3);
        assert_eq!(attendance.borrow().people[0].name, "Ana");
        drop(attendance);
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(follow, check);
    })
    .await
    .unwrap();
    let requests = tab.requests.lock().unwrap();
    assert_eq!(requests.iter().filter(|r| r.contains("/epconv")).count(), 1);
    assert!(
        requests
            .iter()
            .any(|r| r.contains(NOTIFY) && r.contains("example.test/after/callAgent/"))
    );
    assert_eq!(requests.iter().filter(|r| r.contains(LEAVE)).count(), 1);
}

pub(super) async fn demo_engine(tab: Arc<MeetingTab>) -> (CallEngine, impl Sized, impl Sized) {
    let session = Session::with_transport(
        tab,
        SessionConfig {
            native_http: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    CallEngine::with_endpoint(
        session.clone(),
        session,
        EngineConfig::default(),
        crate::signaling::SelfIdentity {
            object_id: "local".into(),
            display_name: "Demo".into(),
        },
        endpoint("before"),
        Liveness::default(),
        None,
        crate::signaling::EPCONV_URL,
    )
}

pub(super) fn demo_options() -> CallOptions {
    CallOptions {
        audio: AudioMode::Silence,
        video: VideoMode::Off,
        relay_host: "127.0.0.1".into(),
        // The parallel SDP tests use the same native WebRTC thread. A slow
        // offer can time out there; leave room for drive's real retry.
        reconnect_window: Duration::from_secs(120),
        data_channel: false,
        trace: false,
        ..Default::default()
    }
}

pub(super) fn demo_meeting() -> Plan {
    Plan::Outgoing(CallSpec::Meeting(MeetingTarget {
        thread_id: "demo".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    }))
}

async fn run_meeting(outcome: Outcome) {
    let tab = Arc::new(MeetingTab {
        missed_mute: outcome == Outcome::MissedMute,
        ..Default::default()
    });
    let (engine, _events, _stop) = demo_engine(tab.clone()).await;
    let mut diagnostics = engine.subscribe_recovery();
    let mut options = demo_options();
    if outcome == Outcome::DirectStopShare {
        options.video = VideoMode::Pattern;
    }
    let plan = demo_meeting();
    let (mut handle, mut control) = crate::control::call_channel();
    let mut live = Live::default();
    let mut state = CallState::Connecting;
    let mut report = CallReport::default();
    let timeline = Timeline::new(false);
    let mut started = false;
    let mut sent_answer = None;
    let mut connected = false;
    let mut periodic = false;
    let mut finished = false;
    let mut deadline = None;
    let mut retrying = false;
    let mut stale_original = false;
    let mut delayed_ack = false;
    let mut retry_started = None;
    let before_tick = |s: &mut setup::DriveState, state: &CallState, _: &mut CallControl| {
        if finished {
            assert!(
                outcome != Outcome::LateReplacement,
                "expired recovery continued"
            );
            return;
        }
        if outcome == Outcome::DirectStopShare {
            if !started {
                started = true;
                s.layout = Layout::OneToOne;
                s.remote_set = true;
                s.negotiator.answered_incoming(false);
                s.media_links
                    .insert("mediaRenegotiation".into(), OFFER.into());
                let source = crate::screen::ShareSource {
                    id: 1,
                    kind: crate::screen::ShareKind::Screen,
                    title: "Test screen".into(),
                    camera: None,
                };
                s.local_video.start_share(&source).unwrap();
                handle.commands.send(CallCommand::StopShare).unwrap();
                return;
            }
            if s.same_peer
                .as_ref()
                .is_some_and(|pending| pending.change == Change::Share(false))
            {
                assert!(!s.local_video.sharing());
                assert!(
                    tab.requests
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|request| request.contains(OFFER))
                );
                finished = true;
                handle.commands.send(CallCommand::Hangup).unwrap();
            }
            return;
        }
        if outcome == Outcome::ParkedShareSound {
            if !started {
                started = true;
                s.local_hold = true;
                s.share_sound_wanted = false;
                handle
                    .commands
                    .send(CallCommand::SetShareSound(true))
                    .unwrap();
            }
            assert!(!s.share_sound_wanted);
            while let Ok(update) = handle.updates.try_recv() {
                if matches!(update, CallUpdate::Notice(text) if text == ON_HOLD_NOTICE) {
                    finished = true;
                    handle.commands.send(CallCommand::Hangup).unwrap();
                    break;
                }
            }
            return;
        }
        if !started {
            // Start at an accepted mixer meeting and interrupt the active peer.
            started = true;
            s.remote_set = true;
            s.negotiator.answered_incoming(outcome != Outcome::Escalate);
            s.keep_alive_link = Some(LEG.into());
            s.media_links.insert("callLeg".into(), LEG.into());
            s.media_links
                .insert("mediaRenegotiation".into(), OFFER.into());
            if outcome == Outcome::RecoveredBeforeOffer {
                queue_connections(
                    &mut s.current,
                    &[PeerConnectionState::Connected, PeerConnectionState::Failed],
                );
            } else {
                queue_connections(&mut s.current, &[PeerConnectionState::Connected]);
            }
            if outcome == Outcome::Escalate {
                let (tx, rx) = mpsc::unbounded_channel();
                s.callbacks = rx;
                tx.send(TrouterCallback {
                    request_id: 0,
                    content_encoding: None,
                    path: format!("callAgent/{}/mixer/call/acceptance/", s.links.call_id()),
                    body: json!({"callAcceptance":{"mediaContent":{"blob":"","fromMixer":true},
                        "links":{"callLeg":NEXT_LEG,"mediaRenegotiation":OFFER}}})
                    .to_string(),
                })
                .unwrap();
                return;
            }
            engine.inner.announce_endpoint(endpoint("after"));
            return;
        }
        if outcome == Outcome::Escalate {
            if let Some(next) = &mut s.next {
                assert!(!next.recovery);
                if sent_answer.is_none() {
                    sent_answer = Some(queue_answer(&mut s.callbacks, s.links.call_id(), next));
                } else if s.callbacks.is_empty() && !connected {
                    connected = true;
                    queue_connections(&mut next.session, &[PeerConnectionState::Connected]);
                }
            } else if connected {
                assert_eq!(s.keep_alive_link.as_deref(), Some(NEXT_LEG));
                finished = true;
                handle.commands.send(CallCommand::Hangup).unwrap();
            }
            return;
        }
        if outcome == Outcome::MissedMute {
            assert!(s.next.is_none() && s.reconnect_deadline.is_none());
            while let Ok(detail) = diagnostics.try_recv() {
                if detail == "no roster snapshot, retrying conversation once" {
                    retry_started = Some(Instant::now());
                    s.keep_alive_at = Some(Instant::now());
                }
            }
            if let Some(start) = retry_started {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "missed roster retry"
                );
            }
            if s.roster
                .members()
                .iter()
                .any(|m| m.mri == "gone" && m.muted)
            {
                finished = true;
                handle.commands.send(CallCommand::Hangup).unwrap();
            }
            return;
        }
        if outcome == Outcome::RecoveredBeforeOffer {
            assert!(s.next.is_none());
            if matches!(state, CallState::Reconnecting { .. }) {
                assert!(s.restart_requested);
                deadline = s.reconnect_deadline;
                // Delay the notification until after the restart wake.
                s.current.scripted_state = Some(PeerConnectionState::Connected);
            } else if deadline.is_some() {
                assert!(matches!(state, CallState::Connected { .. }));
                assert!(!s.restart_requested && !s.restart_attempted);
                assert!(s.reconnect_deadline.is_none());
                finished = true;
                handle.commands.send(CallCommand::Hangup).unwrap();
            }
            return;
        }
        if deadline.is_none()
            && matches!(state, CallState::Connected { .. })
            && s.current.connected()
        {
            queue_connections(&mut s.current, &[PeerConnectionState::Failed]);
        }
        if let Some(next) = &mut s.next {
            assert!(next.recovery);
            assert!(matches!(state, CallState::Reconnecting { .. }));
            assert_eq!(
                *deadline.get_or_insert(s.reconnect_deadline.unwrap()),
                s.reconnect_deadline.unwrap()
            );
            if outcome == Outcome::LateReplacement && next.connected {
                // The connection event won select! just as the window expired.
                s.reconnect_deadline = Some(Instant::now());
                finished = true;
                return;
            }
            if outcome == Outcome::Timeout {
                if retrying {
                    assert!(next.offered.is_some());
                    assert_eq!(
                        tab.requests
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|r| r.contains(OFFER) && r.contains("newOffer"))
                            .count(),
                        2
                    );
                    finished = true;
                    handle.commands.send(CallCommand::Hangup).unwrap();
                    return;
                }
                s.portal_pending = Some(ShareKind::Window);
                s.share_pending = Some(ShareSource {
                    id: 7,
                    kind: ShareKind::Screen,
                    title: "demo".into(),
                    camera: None,
                });
                next.deadline = Some(Instant::now());
                return;
            }
            if sent_answer.is_none() {
                next.deadline = deadline;
                // A second, rejected answer must not consume the first one's callback.
                s.current
                    .note_answer(Some("live".into()), None, &Ok(json!({})));
                s.current.note_answer(
                    Some("rejected".into()),
                    None,
                    &Err(Error::Signaling("mediaAnswer rejected".into())),
                );
                sent_answer = Some(queue_answer(&mut s.callbacks, s.links.call_id(), next));
            }
            if next.recovery_answer.is_some()
                && s.callbacks.is_empty()
                && !connected
                // A retried link refresh may already have replaced joined-1.
                // Only Promote asserts the exact adoption/keep-alive sequence.
                && s.roster.members().iter().any(|m| {
                    m.mri == "joined-1" || (outcome != Outcome::Promote && m.mri.starts_with("joined-"))
                })
            {
                assert_eq!(next.recovery_answer, sent_answer);
                assert_eq!(s.media_links["callLeg"], LEG);
                assert_eq!(s.media_links["mediaRenegotiation"], NEW_CONTROL);
                assert!(!next.leg_links.contains_key("mediaRenegotiation"));
                assert_eq!(s.roster.members().len(), 1);
                if !stale_original {
                    stale_original = true;
                    queue_connections(
                        &mut s.current,
                        &[PeerConnectionState::Connected, PeerConnectionState::Failed],
                    );
                    return;
                }
                if !s.current.events.is_empty() {
                    return;
                }
                connected = true;
                if outcome == Outcome::Promote {
                    s.current.pending_acks = vec![PendingAnswerAck::new("late")];
                }
                if outcome == Outcome::ReplacementFailed {
                    queue_connections(
                        &mut next.session,
                        &[PeerConnectionState::Connected, PeerConnectionState::Failed],
                    );
                    return;
                }
                let peer = if matches!(outcome, Outcome::Promote | Outcome::LateReplacement) {
                    &mut next.session
                } else {
                    &mut s.current
                };
                queue_connections(peer, &[PeerConnectionState::Connected]);
            }
            return;
        }
        if outcome == Outcome::Timeout && deadline.is_some() {
            assert_eq!(s.reconnect_deadline, deadline);
            if retrying {
                return;
            }
            assert!(s.restart_at.is_some_and(|t| t < deadline.unwrap()));
            assert_eq!(s.share_pending.take().unwrap().id, 7);
            assert_eq!(s.portal_pending.take(), Some(ShareKind::Window));
            retrying = true;
            return;
        } else if outcome == Outcome::ReplacementFailed && connected {
            assert_eq!(s.reconnect_deadline, deadline);
            assert!(s.restart_at.is_some());
            assert_eq!(s.keep_alive_link.as_deref(), Some(LEG));
        } else if connected {
            assert!(matches!(state, CallState::Connected { .. }));
            assert!(s.reconnect_deadline.is_none());
            assert_eq!(s.media_links["mediaRenegotiation"], NEW_CONTROL);
            if outcome == Outcome::Promote {
                assert_eq!(s.keep_alive_link.as_deref(), Some(NEXT_LEG));
                if !delayed_ack {
                    delayed_ack = true;
                    let (tx, rx) = mpsc::unbounded_channel();
                    s.callbacks = rx;
                    tx.send(TrouterCallback {
                        request_id: 3,
                        content_encoding: None,
                        path: format!(
                            "callAgent/{}/late/call/mediaAcknowledgement/",
                            s.links.call_id()
                        ),
                        body: json!({"mediaAcknowledgement":{"links":{
                            "callLeg":LEG,"mediaRenegotiation":OFFER
                        }}})
                        .to_string(),
                    })
                    .unwrap();
                    return;
                }
                // Leg adoption must repair the new leg before a periodic
                // keep-alive renews the same conversation again.
                if !periodic && s.roster.members().iter().any(|m| m.mri == "joined-2") {
                    periodic = true;
                    s.keep_alive_at = Some(Instant::now());
                }
                if !s.roster.members().iter().any(|m| m.mri == "joined-3") {
                    return;
                }
                assert!(s.callbacks.is_empty());
            } else {
                assert_eq!(s.keep_alive_link.as_deref(), Some(LEG));
            }
        } else {
            return;
        }
        finished = true;
        handle.commands.send(CallCommand::Hangup).unwrap();
    };
    let recording = Arc::default();
    let drive_future = drive(
        &engine.inner,
        &options,
        &timeline,
        &recording,
        plan,
        &mut live,
        &mut control,
        &mut state,
        &mut report,
        before_tick,
    );
    assert!(
        std::mem::size_of_val(&drive_future) < 16 * 1024,
        "call::drive future grew too large for small Windows stacks: {} bytes",
        std::mem::size_of_val(&drive_future)
    );
    let result = timeout(Duration::from_secs(150), Box::pin(drive_future)).await;
    if outcome == Outcome::LateReplacement {
        assert_eq!(
            state,
            CallState::Ended {
                reason: crate::state::EndReason::Dropped
            }
        );
        assert_eq!(live.peers.len(), 2);
        assert_ne!(
            live.peers[0].connection_state(),
            PeerConnectionState::Closed
        );
    } else if outcome == Outcome::RecoveredBeforeOffer {
        assert!(report.peer_connected_ms.is_some());
        assert_eq!(live.peers.len(), 1);
        assert!(
            !tab.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.contains("newOffer"))
        );
    } else if matches!(
        outcome,
        Outcome::MissedMute | Outcome::ParkedShareSound | Outcome::DirectStopShare
    ) {
        assert_eq!(live.peers.len(), 1);
    } else if finished {
        assert_eq!(live.peers.len(), if retrying { 3 } else { 2 });
        let closed = usize::from(!matches!(outcome, Outcome::Promote | Outcome::Escalate));
        assert_eq!(
            live.peers[closed].connection_state(),
            PeerConnectionState::Closed
        );
        assert_ne!(
            live.peers[1 - closed].connection_state(),
            PeerConnectionState::Closed
        );
    }
    for peer in &live.peers {
        peer.close();
    }
    if let Some(broker) = live.broker {
        broker.abort();
    }
    let recovery_events: Vec<_> = timeline
        .entries()
        .into_iter()
        .filter(|e| e.label.contains("recovery") || e.label.contains("replacement"))
        .collect();
    assert!(
        matches!(result, Ok(Ok(()))) && finished,
        "{result:?}: {recovery_events:?}"
    );
    let mut roster = Vec::new();
    while let Ok(update) = handle.updates.try_recv() {
        match update {
            CallUpdate::Notice(text) => assert_ne!(text, VIDEO_FAILED_NOTICE),
            CallUpdate::Roster(entries) => roster = entries,
            _ => {}
        }
    }
    if outcome == Outcome::MissedMute {
        assert_eq!(roster.len(), 1);
        assert!(roster[0].muted);
        let requests = tab.requests.lock().unwrap();
        assert!(retry_started.unwrap().elapsed() >= Duration::from_millis(1900));
        assert_eq!(requests.iter().filter(|r| r.contains(NOTIFY)).count(), 3);
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.contains(LEG) && r.contains("mediaAnswer"))
                .count(),
            1
        );
    } else if outcome == Outcome::Promote {
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].mri, "joined-3");
        let requests = tab.requests.lock().unwrap();
        let notifications: Vec<_> = requests.iter().filter(|r| r.contains(NOTIFY)).collect();
        assert_eq!(notifications.len(), 3);
        for request in notifications {
            for field in [
                "participants",
                "rosterUpdate",
                "conversationUpdate",
                "example.test/after/callAgent/",
            ] {
                assert!(request.contains(field), "missing {field}");
            }
        }
        for leg in [LEG, NEXT_LEG] {
            assert!(requests.iter().any(|r| r.contains(leg)
                && r.contains("mediaAnswer")
                && r.contains("example.test/after/callAgent/")));
        }
    }
}

#[tokio::test]
async fn a_parked_meeting_rejects_queued_share_sound_changes() {
    run_meeting(Outcome::ParkedShareSound).await;
}

#[tokio::test]
async fn drive_uses_mixer_acceptance_leg_when_escalation_answer_omits_it() {
    run_meeting(Outcome::Escalate).await;
}

#[tokio::test]
async fn drive_repairs_a_missed_mute_even_after_an_early_empty_heartbeat() {
    run_meeting(Outcome::MissedMute).await;
}

#[tokio::test]
async fn drive_promotes_answered_replacement_repairs_its_leg_and_renews_roster() {
    run_meeting(Outcome::Promote).await;
}

#[tokio::test]
async fn drive_records_queued_connection_and_skips_offer_when_failed_peer_recovers() {
    run_meeting(Outcome::RecoveredBeforeOffer).await;
}

#[tokio::test]
async fn drive_drops_meeting_instead_of_promoting_after_reconnect_deadline() {
    run_meeting(Outcome::LateReplacement).await;
}

#[tokio::test]
async fn drive_cancels_answered_replacement_when_original_recovers() {
    run_meeting(Outcome::OriginalRecovered).await;
}

#[tokio::test]
async fn drive_keeps_original_and_deadline_when_replacement_connected_then_failed() {
    run_meeting(Outcome::ReplacementFailed).await;
}

#[tokio::test]
async fn drive_retries_lost_answer_without_consuming_queued_sharing_or_failing_video() {
    run_meeting(Outcome::Timeout).await;
}

/// The requests of one prepared join, without the escapes of the page script.
async fn prepared_join(click: bool, refused: bool) -> Vec<String> {
    let tab = Arc::new(MeetingTab {
        first_entry_fails: refused,
        ..Default::default()
    });
    let session = Session::with_transport(
        tab.clone(),
        SessionConfig {
            native_http: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (engine, _events, _stop) = CallEngine::with_endpoint(
        session.clone(),
        session,
        EngineConfig::default(),
        crate::signaling::SelfIdentity {
            object_id: "local".into(),
            display_name: "Demo".into(),
        },
        endpoint("before"),
        Liveness::default(),
        None,
        crate::signaling::EPCONV_URL,
    );
    let options = CallOptions {
        audio: AudioMode::Silence,
        video: VideoMode::Off,
        relay_host: "127.0.0.1".into(),
        concurrent: true,
        ..Default::default()
    };
    let plan = Plan::Outgoing(CallSpec::Meeting(MeetingTarget {
        thread_id: "demo".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    }));
    let requests = || -> Vec<String> {
        let sent = tab.requests.lock().unwrap();
        sent.iter().map(|r| r.replace('\\', "")).collect()
    };
    let (prepared, control) = PreparedCall::new();
    let runner = engine.clone();
    let run = tokio::spawn(async move { Box::pin(runner.run(plan, options, control)).await });
    let user = async {
        let joined = |r: &String| r.contains("\"preheatProperties\":1");
        while !requests().iter().any(joined) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !requests()
                .iter()
                .any(|r| r.contains(ENDPOINT_STATE) || r.contains(LEAVE)),
            "nothing goes out before the click"
        );
        if !click {
            return drop(prepared);
        }
        let (handle, click) = prepared
            .join(crate::camera::CameraStart::Off, DeviceChoice::SystemDefault)
            .expect("waits for the click");
        click.send();
        let entries = if refused { 2 } else { 1 };
        while requests()
            .iter()
            .filter(|r| r.contains(ENDPOINT_STATE))
            .count()
            < entries
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        handle.commands.send(CallCommand::Hangup).unwrap();
    };
    let (ended, ()) = timeout(Duration::from_secs(60), async { tokio::join!(run, user) })
        .await
        .expect("the call ends");
    ended.unwrap().unwrap();
    requests()
}

#[tokio::test]
async fn a_prepared_join_enters_the_meeting_only_with_the_click() {
    let requests = prepared_join(true, false).await;
    let entered: Vec<_> = requests
        .iter()
        .filter(|r| r.contains(ENDPOINT_STATE))
        .collect();
    assert_eq!(entered.len(), 1);
    assert!(entered[0].contains("\"preheatProperties\":0"));
    assert!(entered[0].contains("\"isMuted\":true"));
}

#[tokio::test]
async fn a_refused_prepared_join_joins_the_normal_way() {
    let requests = prepared_join(true, true).await;
    let entered: Vec<_> = requests
        .iter()
        .filter(|r| r.contains(ENDPOINT_STATE))
        .collect();
    assert_eq!(entered.len(), 2);
    assert!(entered[0].contains("\"preheatProperties\":0"));
    assert!(!entered[1].contains("preheatProperties"));
    let joins = |preheat: bool| {
        let joins = requests.iter().filter(|r| r.contains("callInvitation"));
        joins
            .filter(|r| r.contains("\"preheatProperties\":1") == preheat)
            .count()
    };
    assert_eq!((joins(true), joins(false)), (1, 1));
}

#[tokio::test]
async fn a_cancelled_preview_leaves_without_ever_entering() {
    let requests = prepared_join(false, false).await;
    assert!(!requests.iter().any(|r| r.contains(ENDPOINT_STATE)));
    assert_eq!(requests.iter().filter(|r| r.contains(LEAVE)).count(), 1);
}

#[test]
fn drive_direct_stop_share_fits_on_one_mib_stack() {
    std::thread::Builder::new()
        .name("drive-1mib-stack".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(run_meeting(Outcome::DirectStopShare));
        })
        .unwrap()
        .join()
        .expect("direct StopShare must not overflow a 1 MiB stack");
}

const UPDATE_MD: &str = "https://teams.microsoft.com/update-md";

fn update_md_bodies(requests: &[String]) -> Vec<Value> {
    requests
        .iter()
        .filter_map(|script| {
            let url_pos = script.find(UPDATE_MD)?;
            let tail = &script[url_pos..];
            let body_key = tail.find(r#""body":"#)?;
            let body_value = &tail[body_key + r#""body":"#.len()..];
            let mut stream = serde_json::Deserializer::from_str(body_value).into_iter::<String>();
            let raw_body = stream.next()?.ok()?;
            serde_json::from_str::<Value>(&raw_body).ok()
        })
        .collect()
}

fn share_source() -> ShareSource {
    ShareSource {
        id: 1,
        kind: ShareKind::Screen,
        title: "Synthetic screen".into(),
        camera: None,
    }
}

fn roster_push(
    call_id: &str,
    request_id: i64,
    sequence: u64,
    participants: Value,
) -> TrouterCallback {
    TrouterCallback {
        request_id,
        content_encoding: None,
        path: format!("callAgent/{call_id}/roster/conversation/rosterUpdate/"),
        body: json!({
            "type": "Delta",
            "sequenceNumber": sequence,
            "participants": participants,
        })
        .to_string(),
    }
}

fn share_member(
    version: u64,
    endpoint_id: &str,
    participant_id: &str,
    direction: &str,
    source_id: u32,
    md_request_id: Option<u32>,
) -> Value {
    let mut stream = json!({
        "type": "applicationsharing-video",
        "direction": direction,
        "sourceId": source_id,
    });
    if let Some(id) = md_request_id {
        stream["mdRequestId"] = json!(id);
    }
    json!({
        "version": version,
        "state": "active",
        "details": {"displayName": "Participant"},
        "endpoints": {
            (endpoint_id): {
                "participantId": participant_id,
                "call": {"mediaStreams": [stream]},
            }
        }
    })
}

fn conference_answer_sdp(offered: &OfferedMedia) -> String {
    accepting_sdp(&offered.signaled.sdp)
}

fn accepting_sdp(offer: &str) -> String {
    let mut sdp = String::new();
    let mut in_share = false;
    for line in offer.lines() {
        if line.starts_with("a=msid:")
            || line.starts_with("a=ssrc")
            || line.starts_with("a=x-ssrc-range:")
        {
            continue;
        }
        if line.starts_with("m=") {
            in_share = false;
        }
        if line == "a=label:applicationsharing-video" {
            in_share = true;
        }
        let rewritten = line
            .replace("setup:actpass", "setup:active")
            // A later offer names our role, and the other side keeps its own.
            .replace("setup:passive", "setup:active")
            .replace("a=recvonly", "a=sendonly");
        sdp.push_str(&rewritten);
        sdp.push_str("\r\n");
        if in_share && line == "a=label:applicationsharing-video" {
            sdp.push_str("a=x-source-streamid:207\r\n");
        }
    }
    sdp
}

async fn run_meeting_share_scenario(
    listen_only: bool,
    step: impl FnMut(
        &mut setup::DriveState,
        &mpsc::UnboundedSender<TrouterCallback>,
        &mpsc::UnboundedSender<CallCommand>,
        &mut Vec<CallUpdate>,
        &Arc<std::sync::Mutex<Vec<String>>>,
    ) -> bool
    + Send,
) -> (Vec<CallUpdate>, Vec<Value>) {
    run_meeting_share_scenario_with_tab(listen_only, MeetingTab::default(), step).await
}

async fn run_meeting_share_scenario_with_tab(
    listen_only: bool,
    tab: MeetingTab,
    mut step: impl FnMut(
        &mut setup::DriveState,
        &mpsc::UnboundedSender<TrouterCallback>,
        &mpsc::UnboundedSender<CallCommand>,
        &mut Vec<CallUpdate>,
        &Arc<std::sync::Mutex<Vec<String>>>,
    ) -> bool
    + Send,
) -> (Vec<CallUpdate>, Vec<Value>) {
    let tab = Arc::new(tab);
    let session = Session::with_transport(
        tab.clone(),
        SessionConfig {
            native_http: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (engine, _events, _stop) = CallEngine::with_endpoint(
        session.clone(),
        session,
        EngineConfig::default(),
        crate::signaling::SelfIdentity {
            object_id: "local".into(),
            display_name: "Demo".into(),
        },
        endpoint("before"),
        Liveness::default(),
        None,
        crate::signaling::EPCONV_URL,
    );
    let options = CallOptions {
        audio: AudioMode::Silence,
        video: VideoMode::Pattern,
        relay_host: "127.0.0.1".into(),
        reconnect_window: Duration::from_secs(120),
        data_channel: false,
        trace: false,
        ..Default::default()
    };
    let plan = Plan::Outgoing(CallSpec::Meeting(MeetingTarget {
        thread_id: "demo".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    }));
    let (mut handle, mut control) = crate::control::call_channel();
    let mut live = Live::default();
    let mut state = CallState::Connecting;
    let mut report = CallReport::default();
    let timeline = Timeline::new(false);
    let mut initialized = false;
    let mut finished = false;
    let mut updates = Vec::new();
    let mut cb_tx: Option<mpsc::UnboundedSender<TrouterCallback>> = None;
    let requests = tab.requests.clone();
    let commands = handle.commands.clone();
    let before_tick = |s: &mut setup::DriveState, _: &CallState, _: &mut CallControl| {
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        if finished {
            return;
        }
        if !initialized {
            initialized = true;
            s.audio_disabled = listen_only;
            let answer = conference_answer_sdp(s.offered.as_ref().expect("meeting offer"));
            let (tx, rx) = mpsc::unbounded_channel();
            s.callbacks = rx;
            tx.send(TrouterCallback {
                request_id: 0,
                content_encoding: None,
                path: format!("callAgent/{}/mixer/call/acceptance/", s.links.call_id()),
                body: json!({
                    "callAcceptance": {
                        "mediaContent": {"blob": answer, "fromMixer": true},
                        "links": {
                            "callLeg": LEG,
                            "updateMediaDescriptions": UPDATE_MD
                        }
                    }
                })
                .to_string(),
            })
            .unwrap();
            queue_connections(&mut s.current, &[PeerConnectionState::Connected]);
            cb_tx = Some(tx);
            return;
        }
        if tab.address_changes.swap(false, Ordering::SeqCst) {
            engine.inner.announce_endpoint(endpoint("after"));
        }
        let ready = s.local_video.share_sending() || s.layout == Layout::OneToOne;
        if !s.remote_set || !ready {
            return;
        }
        if step(
            s,
            cb_tx.as_ref().expect("callback sender"),
            &commands,
            &mut updates,
            &requests,
        ) {
            finished = true;
            if tab.stuck_offers {
                let (commands, requests) = (commands.clone(), requests.clone());
                tokio::spawn(async move {
                    while !requests.lock().unwrap().iter().any(|r| r.contains(OFFER)) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    let _ = commands.send(CallCommand::Hangup);
                });
            } else {
                let _ = commands.send(CallCommand::Hangup);
            }
        }
    };
    let result = timeout(
        Duration::from_secs(if tab.stuck_offers { 20 } else { 60 }),
        drive(
            &engine.inner,
            &options,
            &timeline,
            &Arc::default(),
            plan,
            &mut live,
            &mut control,
            &mut state,
            &mut report,
            before_tick,
        ),
    )
    .await;
    while let Ok(update) = handle.updates.try_recv() {
        updates.push(update);
    }
    for peer in &live.peers {
        peer.close();
    }
    if let Some(broker) = live.broker {
        broker.abort();
    }
    assert!(matches!(result, Ok(Ok(()))) && finished, "{result:?}");
    let bodies = update_md_bodies(&tab.requests.lock().unwrap());
    (updates, bodies)
}

#[tokio::test]
async fn drive_meeting_share_takeover_sends_sendonly_with_replacement_context() {
    let mut phase = 0u8;
    let (updates, bodies) =
        run_meeting_share_scenario(false, |s, cb_tx, commands, updates, requests| {
            match phase {
                0 => {
                    cb_tx
                        .send(roster_push(
                            s.links.call_id(),
                            1,
                            2,
                            json!({
                                (s.own_mri.clone()): share_member(2, &s.participant.endpoint_id, &s.participant.participant_id, "recvonly", 101, Some(1)),
                                "8:orgid:ana": share_member(2, "ep-ana", "leg-ana", "sendonly", 301, Some(1)),
                            }),
                        ))
                        .unwrap();
                    phase = 1;
                }
                1 if s.roster.screen_share(&s.own_mri) == Some(("8:orgid:ana".into(), 301)) => {
                    commands.send(CallCommand::StartShare(share_source())).unwrap();
                    phase = 2;
                }
                2 if s.local_video.share_live() => {
                    // Race window: unrelated delta arrives while Ana is still in the roster
                    // and our own stream still carries old mdRequestId 1.
                    cb_tx
                        .send(roster_push(
                            s.links.call_id(),
                            2,
                            3,
                            json!({
                                "8:orgid:other": {
                                    "version": 3,
                                    "state": "active",
                                    "details": {"displayName": "Other"},
                                    "endpoints": {"ep-o": {"call": {}, "endpointState": {"state": {"isMuted": true}}}}
                                }
                            }),
                        ))
                        .unwrap();
                    phase = 3;
                }
                3 if s.roster.members().iter().any(|m| m.mri == "8:orgid:other") => {
                    assert!(
                        s.local_video.share_live(),
                        "outgoing presenter must not steal our takeover before the mixer switches"
                    );
                    // Mixer finishes takeover: Ana becomes recvonly and our request 2 echoes sendonly.
                    cb_tx
                        .send(roster_push(
                            s.links.call_id(),
                            3,
                            4,
                            json!({
                                (s.own_mri.clone()): share_member(4, &s.participant.endpoint_id, &s.participant.participant_id, "sendonly", 101, Some(2)),
                                "8:orgid:ana": share_member(4, "ep-ana", "leg-ana", "recvonly", 301, Some(1)),
                            }),
                        ))
                        .unwrap();
                    phase = 4;
                }
                4 if s.roster.screen_share(&s.own_mri).is_none()
                    && !update_md_bodies(&requests.lock().unwrap()).is_empty()
                    && updates.iter().any(|u| matches!(u, CallUpdate::ScreenShare(None))) =>
                {
                    assert!(s.local_video.share_live());
                    return true;
                }
                _ => {}
            }
            false
        })
        .await;

    assert!(
        updates
            .iter()
            .any(|u| matches!(u, CallUpdate::LocalShare(Some(_))))
    );
    let start_body = &bodies[0]["UpdateMediaDescriptions"]["mediaDescriptions"];
    assert_eq!(start_body["requestId"], 2);
    assert_eq!(
        start_body["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "sendonly",
            "label": "applicationsharing-video",
            "replacementContext": {"scope": "all"}
        })
    );
}

#[tokio::test]
async fn drive_meeting_remote_takeover_stops_local_share_and_routes_new_presenter() {
    let mut phase = 0u8;
    let (updates, bodies) =
        run_meeting_share_scenario(false, |s, cb_tx, commands, _, requests| {
            match phase {
                0 => {
                    commands.send(CallCommand::StartShare(share_source())).unwrap();
                    phase = 1;
                }
                1 if s.local_video.share_live()
                    && !update_md_bodies(&requests.lock().unwrap()).is_empty() =>
                {
                    // Bo takes over presentation in the roster while our stream downgrades.
                    cb_tx
                        .send(roster_push(
                            s.links.call_id(),
                            1,
                            2,
                            json!({
                                (s.own_mri.clone()): share_member(2, &s.participant.endpoint_id, &s.participant.participant_id, "recvonly", 101, Some(2)),
                                "8:orgid:bo": share_member(2, "ep-bo", "leg-bo", "sendonly", 405, Some(1)),
                            }),
                        ))
                        .unwrap();
                    phase = 2;
                }
                2 if !s.local_video.share_live()
                    && update_md_bodies(&requests.lock().unwrap()).len() >= 2 =>
                {
                    // Start sharing again (request 4) and verify own-stream-only downgrade
                    // (without a new remote presenter) also stops local sharing cleanly.
                    commands.send(CallCommand::StartShare(share_source())).unwrap();
                    phase = 3;
                }
                3 if s.local_video.share_live()
                    && update_md_bodies(&requests.lock().unwrap()).len() >= 3 =>
                {
                    cb_tx
                        .send(roster_push(
                            s.links.call_id(),
                            2,
                            3,
                            json!({
                                "8:orgid:bo": share_member(3, "ep-bo", "leg-bo", "recvonly", 405, Some(1)),
                                (s.own_mri.clone()): share_member(3, &s.participant.endpoint_id, &s.participant.participant_id, "recvonly", 101, Some(4)),
                            }),
                        ))
                        .unwrap();
                    phase = 4;
                }
                4 if !s.local_video.share_live()
                    && update_md_bodies(&requests.lock().unwrap()).len() >= 4 =>
                {
                    return true;
                }
                _ => {}
            }
            false
        })
        .await;

    // Fresh share (no remote presenter) omits replacementContext and uses sendonly.
    assert_eq!(
        bodies[0]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "sendonly",
            "label": "applicationsharing-video"
        })
    );
    // Remote takeover stops local share with recvonly.
    assert_eq!(
        bodies[1]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "recvonly"
        })
    );
    // Second share while Bo was presenting carried replacementContext; own downgrade stopped it.
    assert_eq!(
        bodies[2]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "sendonly",
            "label": "applicationsharing-video",
            "replacementContext": {"scope": "all"}
        })
    );
    assert_eq!(
        bodies[3]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "recvonly"
        })
    );

    let first_local_clear = updates
        .iter()
        .position(|u| matches!(u, CallUpdate::LocalShare(None)))
        .expect("LocalShare(None) after remote takeover");
    let bo_stage = updates
        .iter()
        .position(|u| matches!(u, CallUpdate::ScreenShare(Some(mri)) if mri == "8:orgid:bo"))
        .expect("ScreenShare(Some(bo)) after remote takeover");
    assert!(
        first_local_clear < bo_stage,
        "local share must clear before routing the new presenter"
    );
}

#[tokio::test]
async fn drive_meeting_remote_content_share_stops_local_share_and_preserves_listen_only() {
    let mut phase = 0u8;
    let (updates, bodies) = run_meeting_share_scenario(true, |s, cb_tx, commands, _, requests| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live()
                && !update_md_bodies(&requests.lock().unwrap()).is_empty() =>
            {
                let board = json!({
                    "type": "whiteboard",
                    "url": "https://app.whiteboard.microsoft.com/me/whiteboards/1",
                });
                cb_tx
                    .send(roster_push(
                        s.links.call_id(),
                        1,
                        2,
                        json!({"8:orgid:ana": content_presenter(2, "board", board)}),
                    ))
                    .unwrap();
                phase = 2;
            }
            2 if !s.local_video.share_live()
                && update_md_bodies(&requests.lock().unwrap()).len() >= 2 =>
            {
                assert!(s.software_audio.is_none());
                return true;
            }
            _ => {}
        }
        false
    })
    .await;

    assert!(
        updates
            .iter()
            .any(|u| matches!(u, CallUpdate::LocalShare(None)))
    );
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, CallUpdate::Whiteboard(Some(_))))
    );
    assert_eq!(
        bodies[1]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "recvonly"
        })
    );
}

/// Somebody who presents content, as the roster of Teams lists them.
fn content_presenter(version: u64, session: &str, content: Value) -> Value {
    use base64::Engine as _;
    let identifier = base64::engine::general_purpose::STANDARD.encode(content.to_string());
    json!({
        "version": version,
        "state": "active",
        "details": {"id": "8:orgid:ana", "displayName": "Ana"},
        "endpoints": {"ep-ana": {
            "participantId": "leg-ana",
            "call": {},
            "contentSharing": {"sessionInformation": {
                "role": "presenter",
                "contentSharingCorrelationId": format!("correlation-{session}"),
                "contentSharingSessionId": session,
                "contentSharingController": format!("{CONTENT_SHARE}/{session}"),
                "identifier": identifier,
                "subject": content["name"],
                "sessionState": null,
            }},
        }},
    })
}

fn deck() -> Value {
    json!({
        "type": "ppt",
        "name": "Roadmap.pptx",
        "webUrl": "https://contoso.sharepoint.com/:p:/r/Doc.aspx?sourcedoc=1",
    })
}

fn content_shares(updates: &[CallUpdate]) -> Vec<Option<(String, Option<String>)>> {
    updates
        .iter()
        .filter_map(|update| match update {
            CallUpdate::Whiteboard(share) => Some(
                share
                    .as_ref()
                    .map(|share| (share.subject.clone(), share.url.clone())),
            ),
            _ => None,
        })
        .collect()
}

fn shown_deck() -> Option<(String, Option<String>)> {
    Some((
        "Roadmap.pptx".into(),
        Some("https://contoso.sharepoint.com/:p:/r/Doc.aspx?sourcedoc=1".into()),
    ))
}

#[tokio::test]
async fn drive_meeting_shows_a_deck_the_roster_announces_until_it_ends() {
    let mut phase = 0u8;
    let (updates, _) = run_meeting_share_scenario(true, |s, cb_tx, _, updates, requests| {
        let push = |version, member| {
            cb_tx
                .send(roster_push(
                    s.links.call_id(),
                    1,
                    version,
                    json!({"8:orgid:ana": member}),
                ))
                .unwrap();
        };
        let joins = requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.contains(CONTENT_SHARE))
            .count();
        match phase {
            0 => {
                push(2, content_presenter(2, "deck", deck()));
                phase = 1;
            }
            1 if joins == 1 && !content_shares(updates).is_empty() => {
                // Something else about Ana changed: the same deck is not joined again.
                push(3, content_presenter(3, "deck", deck()));
                phase = 2;
            }
            2 if s
                .roster
                .members()
                .iter()
                .any(|member| member.mri == "8:orgid:ana") =>
            {
                push(
                    4,
                    json!({"version": 4, "state": "active", "endpoints": {"ep-ana": {"call": {}}}}),
                );
                phase = 3;
            }
            3 if s.content_share.is_none() => {
                assert_eq!(joins, 1);
                let requests = requests.lock().unwrap();
                let join = requests
                    .iter()
                    .find(|request| request.contains(CONTENT_SHARE))
                    .unwrap();
                assert!(join.contains("/content-share/deck"));
                assert!(join.contains("conversation/contentSharingUpdate/"));
                assert!(join.contains("conversation/contentSharingEnd/"));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;

    assert_eq!(content_shares(&updates), [shown_deck(), None]);
}

#[tokio::test]
async fn drive_meeting_tells_shared_content_a_new_callback_address() {
    let address_changes = Arc::new(AtomicBool::new(false));
    let tab = MeetingTab {
        present: [(
            "8:orgid:ana".to_owned(),
            content_presenter(1, "deck", deck()),
        )]
        .into_iter()
        .collect(),
        content_share: Some(json!({
            "sessionId": "deck",
            "links": {"notificationLinks": format!("{CONTENT_SHARE}/moved")},
        })),
        address_changes: address_changes.clone(),
        missed_roster: Some(Value::Null),
        ..Default::default()
    };
    let mut changed = false;
    let (updates, _) = run_meeting_share_scenario_with_tab(true, tab, |_, _, _, _, requests| {
        let sent = |link: &str, address: &str| {
            requests
                .lock()
                .unwrap()
                .iter()
                .any(|request| request.contains(link) && request.contains(address))
        };
        if !changed && sent("/content-share/deck", "example.test/before") {
            address_changes.store(true, Ordering::SeqCst);
            changed = true;
        }
        sent("/content-share/moved", "example.test/after")
    })
    .await;

    assert_eq!(content_shares(&updates), [shown_deck()]);
}

#[tokio::test]
async fn drive_meeting_goes_back_to_an_older_deck_without_stopping_the_own_share() {
    let deck_of = |who: &str, session: &str, version| {
        let mut presenter = content_presenter(
            version,
            session,
            json!({
                "type": "ppt", "name": session, "webUrl": "https://contoso.sharepoint.com/deck",
            }),
        );
        presenter["details"]["displayName"] = json!(who);
        presenter
    };
    let mut phase = 0u8;
    let (updates, _) = run_meeting_share_scenario(false, |s, cb_tx, commands, _, _| {
        let shown = s.content_share.as_ref().map(|share| share.subject.as_str());
        match phase {
            0 => {
                let both = json!({
                    "8:orgid:ana": deck_of("Ana", "older", 2),
                    "8:orgid:bo": deck_of("Bo", "newer", 3),
                });
                cb_tx
                    .send(roster_push(s.links.call_id(), 1, 3, both))
                    .unwrap();
                phase = 1;
            }
            1 if shown == Some("newer") => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 2;
            }
            2 if s.local_video.share_live() => {
                cb_tx
                    .send(TrouterCallback {
                        request_id: 2,
                        content_encoding: None,
                        path: format!(
                            "callAgent/{}/cs/conversation/contentSharingEnd/",
                            s.links.call_id()
                        ),
                        body: json!({"contentSharingEnd": {
                            "contentSharingCorrelationId": "correlation-newer",
                            "presenter": {"id": "8:orgid:bo"},
                        }})
                        .to_string(),
                    })
                    .unwrap();
                phase = 3;
            }
            3 if shown == Some("older") => {
                assert!(s.local_video.share_live(), "nobody took over");
                return true;
            }
            _ => {}
        }
        false
    })
    .await;

    let shown: Vec<_> = content_shares(&updates)
        .into_iter()
        .map(|share| share.unwrap().0)
        .collect();
    assert_eq!(shown, ["newer", "older"]);
}

#[tokio::test]
async fn drive_meeting_shows_a_board_that_was_shared_before_the_user_joined() {
    let board = |link: &str| format!("https://app.whiteboard.microsoft.com/meeting{link}");
    let tab = MeetingTab {
        present: [(
            "8:orgid:ana".to_owned(),
            content_presenter(1, "board", json!({"type": "whiteboard", "url": board("")})),
        )]
        .into_iter()
        .collect(),
        // Only the answer to the join has the link that lets a guest in.
        content_share: Some(json!({
            "sessionId": "board",
            "presenter": {"id": "8:orgid:ana"},
            "sessionState": json!({"url": board("?encodedShareLink=1")}).to_string(),
        })),
        ..Default::default()
    };
    let (updates, _) = run_meeting_share_scenario_with_tab(true, tab, |s, _, _, _, _| {
        s.content_share
            .as_ref()
            .and_then(|share| share.url.as_deref())
            .is_some_and(|url| url.contains("encodedShareLink"))
    })
    .await;

    let shown: Vec<_> = content_shares(&updates)
        .into_iter()
        .map(|share| share.unwrap().1.unwrap())
        .collect();
    assert_eq!(shown, [board(""), board("?encodedShareLink=1")]);
}

#[tokio::test]
async fn drive_meeting_companion_takeover_cancels_queued_share_and_routes_companion_screen() {
    let mut phase = 0u8;
    let mut extra_peer: Option<PeerConnection> = None;
    let (updates, bodies) =
        run_meeting_share_scenario(false, |s, cb_tx, commands, updates, requests| {
            match phase {
                0 => {
                    commands
                        .send(CallCommand::StartShare(share_source()))
                        .unwrap();
                    phase = 1;
                }
                1 if s.local_video.share_live()
                    && !update_md_bodies(&requests.lock().unwrap()).is_empty() =>
                {
                    // Hold a pending replacement peer so `StartShare` queues into
                    // `s.share_pending` (and `s.portal_pending` waits on it) instead
                    // of starting immediately before the takeover arrives.
                    let pending = open_peer(&s.factory, &s.grant, "127.0.0.1", false).unwrap();
                    extra_peer = Some(pending.peer.clone());
                    s.next = Some(NextPeer {
                        session: pending,
                        offered: None,
                        answered: None,
                        leg_links: BTreeMap::new(),
                        remote_audio: None,
                        reply_tags: Vec::new(),
                        deadline: None,
                        recovery: false,
                        recovery_answer: None,
                        connected: false,
                        retargeted: false,
                        remote_audio_inactive: false,
                    });
                    s.share_pending = Some(ShareSource {
                        id: 9,
                        kind: ShareKind::Window,
                        title: "Queued window".into(),
                        camera: None,
                    });
                    s.portal_pending = Some(ShareKind::Window);
                    cb_tx
                        .send(roster_push(
                            s.links.call_id(),
                            1,
                            2,
                            json!({
                                (s.own_mri.clone()): {
                                    "version": 2,
                                    "state": "active",
                                    "details": {"displayName": "Demo"},
                                    "endpoints": {
                                        (&s.participant.endpoint_id): {
                                            "participantId": &s.participant.participant_id,
                                            "call": {"mediaStreams": [{
                                                "type": "applicationsharing-video",
                                                "direction": "recvonly",
                                                "sourceId": 101,
                                                "mdRequestId": 2
                                            }]}
                                        },
                                        "ep-phone": {
                                            "participantId": "leg-phone",
                                            "call": {"mediaStreams": [{
                                                "type": "applicationsharing-video",
                                                "direction": "sendonly",
                                                "sourceId": 109,
                                                "mdRequestId": 1
                                            }]}
                                        }
                                    }
                                }
                            }),
                        ))
                        .unwrap();
                    phase = 2;
                }
                2 if !s.local_video.share_live()
                    && update_md_bodies(&requests.lock().unwrap()).len() >= 2 =>
                {
                    assert!(
                        s.share_pending.is_none(),
                        "takeover must cancel queued share source"
                    );
                    assert!(
                        s.portal_pending.is_none(),
                        "takeover must cancel queued portal share"
                    );
                    assert_eq!(s.video.router().key_for(SHARE_MID), Some(VideoKey::Screen));
                    assert!(
                        updates.iter().any(
                            |u| matches!(u, CallUpdate::ScreenShare(Some(mri)) if mri == &s.own_mri)
                        ),
                        "companion device share must be routed to the stage"
                    );
                    if let Some(pending) = s.next.take() {
                        pending.session.peer.close();
                    }
                    return true;
                }
                _ => {}
            }
            false
        })
        .await;
    if let Some(peer) = extra_peer {
        peer.close();
    }

    assert!(
        updates
            .iter()
            .any(|u| matches!(u, CallUpdate::LocalShare(None)))
    );
    assert_eq!(
        bodies[1]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
        json!({
            "mid": SHARE_MID,
            "direction": "recvonly"
        })
    );
}

#[tokio::test]
async fn drive_failed_share_switch_rechecks_roster_and_stops_downgraded_share() {
    for (status, failure_body) in [
        (500, json!({})),
        (
            491,
            json!({
                "operationFailure": {
                    "reason": "clientError",
                    "code": 491,
                    "subCode": 10027,
                    "phrase": "Escalation in progress."
                }
            }),
        ),
    ] {
        let release = Arc::new(tokio::sync::Notify::new());
        let tab = MeetingTab {
            gated_md: vec![Arc::new(GatedMd {
                request_id: 3,
                status,
                body: failure_body,
                release: release.clone(),
            })],
            ..Default::default()
        };
        let mut phase = 0u8;
        let (updates, bodies) =
            run_meeting_share_scenario_with_tab(false, tab, |s, cb_tx, commands, _, requests| {
                match phase {
                    0 => {
                        commands
                            .send(CallCommand::StartShare(share_source()))
                            .unwrap();
                        phase = 1;
                    }
                    1 if s.local_video.share_live()
                        && !update_md_bodies(&requests.lock().unwrap()).is_empty() =>
                    {
                        // Confirm request 2 in the roster, then start a source switch (request 3).
                        cb_tx
                            .send(roster_push(
                                s.links.call_id(),
                                1,
                                2,
                                json!({
                                    (s.own_mri.clone()): share_member(
                                        2,
                                        &s.participant.endpoint_id,
                                        &s.participant.participant_id,
                                        "sendonly",
                                        101,
                                        Some(2),
                                    ),
                                }),
                            ))
                            .unwrap();
                        phase = 2;
                    }
                    2 if s.roster.screen_source_of(&s.own_mri) == Some(101) => {
                        commands
                            .send(CallCommand::StartShare(ShareSource {
                                id: 2,
                                kind: ShareKind::Window,
                                title: "Second window".into(),
                                camera: None,
                            }))
                            .unwrap();
                        phase = 3;
                    }
                    3 if update_md_bodies(&requests.lock().unwrap()).len() >= 2 => {
                        // While request 3 is held in flight, roster downgrades request 2 to recvonly.
                        cb_tx
                            .send(roster_push(
                                s.links.call_id(),
                                2,
                                3,
                                json!({
                                    (s.own_mri.clone()): share_member(
                                        3,
                                        &s.participant.endpoint_id,
                                        &s.participant.participant_id,
                                        "recvonly",
                                        101,
                                        Some(2),
                                    ),
                                }),
                            ))
                            .unwrap();
                        phase = 4;
                    }
                    4 if s.roster.screen_source_of(&s.own_mri).is_none() => {
                        // Still sharing while request 3 is pending; now let request 3 fail/refuse.
                        assert!(s.local_video.share_live());
                        release.notify_one();
                        phase = 5;
                    }
                    5 if !s.local_video.share_live()
                        && update_md_bodies(&requests.lock().unwrap()).len() >= 3 =>
                    {
                        assert!(
                            s.description_resend.deadline().is_none(),
                            "superseded 491 refusal must not schedule a dead resend"
                        );
                        return true;
                    }
                    _ => {}
                }
                false
            })
            .await;

        assert!(
            updates
                .iter()
                .any(|u| matches!(u, CallUpdate::LocalShare(None))),
            "status {status}: local share must clear on rollback reconciliation"
        );
        assert_eq!(
            bodies[2]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0],
            json!({
                "mid": SHARE_MID,
                "direction": "recvonly"
            }),
            "status {status}: rollback reconciliation must send recvonly"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum MicRule {
    On,
    Muted,
    QueuedMute,
    PendingHold,
    OnHold,
    MicrophoneStillOpening,
    ListenOnly,
}

/// Runs the sound cleanup of an ended share on a real call whose computer-sound bridge still
/// runs, with the microphone track switched on as if nothing had silenced it yet.
fn end_share_sound(s: &mut setup::DriveState, rule: MicRule) {
    let device = DeviceChoice::SystemDefault;
    let audio = AudioSetup::start(
        &s.factory,
        AudioMode::Silence,
        0.,
        &device,
        &device,
        s.mic_settings,
    );
    s.track = audio.track.clone();
    audio.set_track_enabled(true);
    let plan = SoftwareAudioPlan::wanted(s.mic_settings, true, false).unwrap();
    let bridge = SoftwareAudio::start(
        &s.factory,
        AudioMode::Silence,
        0.,
        &device,
        plan,
        false,
        None,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
    )
    .unwrap();
    swap_audio_track(&s.current.peer, &bridge.track).unwrap();
    s.software_audio = Some(bridge);
    let live = Live {
        audio: Some(audio),
        ..Default::default()
    };
    let (mut handle, mut control) = crate::control::call_channel();
    let timeline = Timeline::new(false);
    // A meeting starts muted, which would hide what the other rules do.
    s.muted = false;
    match rule {
        MicRule::On => {}
        MicRule::Muted => s.muted = true,
        MicRule::QueuedMute => handle
            .commands
            .send(CallCommand::Mute(crate::MuteCommand::Mute))
            .unwrap(),
        MicRule::PendingHold => {
            s.glare_resend = Some(GlareResend {
                change: Change::hold(),
                reply_tags: Vec::new(),
                at: Instant::now() + Duration::from_secs(60),
            })
        }
        MicRule::OnHold => s.local_hold = true,
        MicRule::MicrophoneStillOpening => s.mic = mic_start::MicStart::released(),
        MicRule::ListenOnly => s.audio_disabled = true,
    }

    sync_share_software_audio(s, &CallOptions::default(), &live, &mut control, &timeline);

    assert!(
        s.software_audio.is_none(),
        "{rule:?}: computer sound runs on"
    );
    assert_eq!(
        handle.updates.try_recv().ok(),
        Some(CallUpdate::ShareSound(false)),
        "{rule:?}"
    );
    let enabled = live.audio.as_ref().unwrap().track.enabled();
    if matches!(
        rule,
        MicRule::Muted | MicRule::QueuedMute | MicRule::PendingHold
    ) {
        assert!(!enabled, "{rule:?}: the microphone track is open");
    }
    if rule == MicRule::On {
        assert!(enabled, "the others must hear the user again");
    }
    // Only the full restart records this line, and it switches WebRTC's recording on.
    let restarts = timeline
        .entries()
        .iter()
        .any(|entry| entry.label == "software audio");
    if matches!(
        rule,
        MicRule::OnHold | MicRule::MicrophoneStillOpening | MicRule::ListenOnly
    ) {
        assert!(!restarts, "{rule:?}: the microphone is opened");
    }

    s.muted = false;
    s.glare_resend = None;
    s.local_hold = false;
    s.mic = mic_start::MicStart::settled();
    s.audio_disabled = false;
}

async fn ended_share_sound_follows(rule: MicRule) {
    run_meeting_share_scenario(false, |s, _, _, _, _| {
        end_share_sound(s, rule);
        true
    })
    .await;
}

#[tokio::test]
async fn an_ended_share_gives_the_microphone_back() {
    ended_share_sound_follows(MicRule::On).await;
}

#[tokio::test]
async fn an_ended_share_keeps_a_muted_microphone_silent() {
    ended_share_sound_follows(MicRule::Muted).await;
}

#[tokio::test]
async fn an_ended_share_obeys_a_mute_that_still_waits() {
    ended_share_sound_follows(MicRule::QueuedMute).await;
}

#[tokio::test]
async fn an_ended_share_stays_silent_while_a_hold_is_asked() {
    ended_share_sound_follows(MicRule::PendingHold).await;
}

#[tokio::test]
async fn an_ended_share_does_not_open_the_microphone_on_hold() {
    ended_share_sound_follows(MicRule::OnHold).await;
}

#[tokio::test]
async fn an_ended_share_leaves_a_microphone_that_still_opens_alone() {
    ended_share_sound_follows(MicRule::MicrophoneStillOpening).await;
}

#[tokio::test]
async fn an_ended_share_does_not_open_the_microphone_in_a_listen_only_call() {
    ended_share_sound_follows(MicRule::ListenOnly).await;
}

/// Ends a live meeting share with `end` and checks that nothing of it stays behind.
async fn meeting_share_ends_clean(
    end: impl Fn(&mut setup::DriveState, &CallOptions, &Live, &mut CallControl, &Timeline) + Send + Sync,
    queued_pick_survives: bool,
) {
    let mut started = false;
    run_meeting_share_scenario(false, |s, _, commands, _, _| {
        if !started {
            started = true;
            commands
                .send(CallCommand::StartShare(share_source()))
                .unwrap();
            return false;
        }
        if !s.local_video.share_live() {
            return false;
        }
        assert!(s.share_takeover.tracks_local_share());
        s.share_pending = Some(share_source());
        let (_handle, mut control) = crate::control::call_channel();
        end(
            s,
            &CallOptions::default(),
            &Live::default(),
            &mut control,
            &Timeline::new(false),
        );
        assert!(!s.local_video.share_live());
        assert!(
            !s.share_takeover.tracks_local_share(),
            "the takeover detection still follows the ended share"
        );
        assert_eq!(s.share_pending.is_some(), queued_pick_survives);
        s.share_pending = None;
        true
    })
    .await;
}

#[tokio::test]
async fn a_stopped_share_leaves_nothing_behind() {
    meeting_share_ends_clean(
        |s, options, live, control, timeline| {
            commands::stop_mixer_share(s, options, live, control, timeline, ShareEnd::Stop);
        },
        false,
    )
    .await;
}

#[tokio::test]
async fn a_share_dropped_with_its_media_leaves_nothing_behind() {
    meeting_share_ends_clean(signaling_loop::drop_drive_local_media, true).await;
}

#[tokio::test]
async fn a_refused_share_leaves_nothing_behind() {
    meeting_share_ends_clean(
        |s, options, live, control, timeline| {
            signaling_loop::undo_drive_change(
                s,
                options,
                live,
                control,
                timeline,
                Change::Share(true),
            )
        },
        true,
    )
    .await;
}

#[tokio::test]
async fn ending_an_unanswered_share_drops_a_queued_pick() {
    meeting_share_ends_clean(
        |s, options, live, control, timeline| {
            stop_unanswered_share(&mut s.local_video);
            let end = ShareEnd::Takeover(ShareStolenReason::RemotePresenter);
            end_share(s, options, live, control, timeline, end);
        },
        false,
    )
    .await;
}

/// The server does not take the first request of a share. The user must not keep presenting to
/// nobody, and the next attempt works.
#[tokio::test]
async fn a_share_the_server_refuses_ends_and_can_be_started_again() {
    let release = Arc::new(tokio::sync::Notify::new());
    release.notify_one();
    let tab = MeetingTab {
        gated_md: vec![Arc::new(GatedMd {
            request_id: 2,
            status: 403,
            body: json!({}),
            release,
        })],
        ..Default::default()
    };
    let mut phase = 0u8;
    let (updates, bodies) =
        run_meeting_share_scenario_with_tab(false, tab, |s, _, commands, updates, requests| {
            let sent = update_md_bodies(&requests.lock().unwrap()).len();
            match phase {
                0 => {
                    commands
                        .send(CallCommand::StartShare(share_source()))
                        .unwrap();
                    phase = 1;
                }
                1 if sent >= 2 => {
                    assert!(!s.local_video.share_live());
                    assert!(!s.share_takeover.tracks_local_share());
                    assert!(
                        updates.contains(&CallUpdate::Notice(SHARE_REFUSED_NOTICE.into())),
                        "{updates:?}"
                    );
                    commands
                        .send(CallCommand::StartShare(share_source()))
                        .unwrap();
                    phase = 2;
                }
                2 if sent >= 3 && !s.share_takeover.awaits_answer() => {
                    assert!(s.local_video.share_live(), "the new attempt must stay");
                    return true;
                }
                _ => {}
            }
            false
        })
        .await;

    let directions: Vec<_> = bodies
        .iter()
        .map(|body| {
            body["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0]["direction"]
                .clone()
        })
        .collect();
    assert_eq!(directions[..3], ["sendonly", "recvonly", "sendonly"]);
    let shown: Vec<_> = updates
        .iter()
        .filter_map(|update| match update {
            CallUpdate::LocalShare(share) => Some(share.is_some()),
            _ => None,
        })
        .collect();
    assert_eq!(shown[..3], [true, false, true]);
}

/// The answer to our request got lost. The mixer may have the share, so it goes on.
#[tokio::test]
async fn a_lost_answer_does_not_end_the_share() {
    let release = Arc::new(tokio::sync::Notify::new());
    release.notify_one();
    let tab = MeetingTab {
        gated_md: vec![Arc::new(GatedMd {
            request_id: 2,
            status: 500,
            body: json!({}),
            release,
        })],
        ..Default::default()
    };
    let mut started = false;
    let (updates, bodies) =
        run_meeting_share_scenario_with_tab(false, tab, |s, _, commands, _, requests| {
            if !started {
                started = true;
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
            }
            let sent = update_md_bodies(&requests.lock().unwrap()).len();
            sent >= 2 && !s.share_takeover.awaits_answer()
        })
        .await;
    assert!(!updates.contains(&CallUpdate::Notice(SHARE_REFUSED_NOTICE.into())));
    assert_eq!(
        bodies[1]["UpdateMediaDescriptions"]["mediaDescriptions"]["descriptions"][0]["direction"],
        "sendonly"
    );
}

/// Every answer gets lost, but the others see the share: the roster shows the first request only
/// after the second one is out. The share must outlive the last resend.
#[tokio::test]
async fn a_share_the_roster_shows_late_outlives_lost_answers() {
    let tab = MeetingTab {
        lost_md_from: Some(2),
        ..Default::default()
    };
    let mut phase = 0u8;
    let mut all_sent = None;
    let (updates, _) =
        run_meeting_share_scenario_with_tab(false, tab, |s, cb_tx, commands, _, requests| {
            let sent = update_md_bodies(&requests.lock().unwrap()).len();
            match phase {
                0 => {
                    commands
                        .send(CallCommand::StartShare(share_source()))
                        .unwrap();
                    phase = 1;
                }
                1 if sent >= 2 => {
                    let own = share_member(
                        2,
                        &s.participant.endpoint_id,
                        &s.participant.participant_id,
                        "sendonly",
                        101,
                        Some(2),
                    );
                    let members = json!({ (s.own_mri.clone()): own });
                    cb_tx
                        .send(roster_push(s.links.call_id(), 1, 2, members))
                        .unwrap();
                    phase = 2;
                }
                2 if sent >= 4 => {
                    let since = *all_sent.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_millis(500) {
                        assert!(s.local_video.share_live(), "the share ended");
                        return true;
                    }
                }
                _ => {}
            }
            false
        })
        .await;
    assert!(
        !updates.contains(&CallUpdate::Notice(SHARE_REFUSED_NOTICE.into())),
        "the user was told that nobody sees the share"
    );
}

/// When the roster shows a first request whose answer got lost, seen from the refusal of the next.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    BeforeTheRefusal,
    AfterTheRefusal,
    Never,
}

/// The user switches the source while the first request is open. Its answer gets lost and every
/// later request is refused.
async fn source_switch_after_a_lost_answer(shown: Shown) {
    let release = [2, 3].map(|_| Arc::new(tokio::sync::Notify::new()));
    let gate = |request_id: u32, status, release: &Arc<tokio::sync::Notify>| {
        Arc::new(GatedMd {
            request_id,
            status,
            body: json!({}),
            release: release.clone(),
        })
    };
    let open = || {
        let release = Arc::new(tokio::sync::Notify::new());
        release.notify_one();
        release
    };
    let mut gated_md = vec![gate(2, 500, &release[0]), gate(3, 403, &release[1])];
    gated_md.extend((4..=6).map(|request_id| gate(request_id, 403, &open())));
    let tab = MeetingTab {
        gated_md,
        ..Default::default()
    };
    let mut phase = 0u8;
    let mut since = None;
    let mut ended = false;
    let (updates, _) =
        run_meeting_share_scenario_with_tab(false, tab, |s, cb_tx, commands, _, requests| {
            let sent = update_md_bodies(&requests.lock().unwrap()).len();
            let show = |s: &setup::DriveState| {
                let own = share_member(
                    2,
                    &s.participant.endpoint_id,
                    &s.participant.participant_id,
                    "sendonly",
                    101,
                    Some(2),
                );
                let members = json!({ (s.own_mri.clone()): own });
                cb_tx
                    .send(roster_push(s.links.call_id(), 1, 2, members))
                    .unwrap();
            };
            match phase {
                0 => {
                    commands
                        .send(CallCommand::StartShare(share_source()))
                        .unwrap();
                    phase = 1;
                }
                1 if sent == 1 => {
                    commands
                        .send(CallCommand::StartShare(ShareSource {
                            id: 2,
                            kind: ShareKind::Window,
                            title: "Second window".into(),
                            camera: None,
                        }))
                        .unwrap();
                    phase = 2;
                }
                2 if s
                    .local_video
                    .share_mid()
                    .is_some_and(|mid| s.media_description_request.is_newest(&mid, 3)) =>
                {
                    release[0].notify_one();
                    phase = 3;
                }
                3 if sent == 2 => {
                    if shown == Shown::BeforeTheRefusal {
                        show(s);
                    }
                    phase = 4;
                }
                4 if shown != Shown::BeforeTheRefusal
                    || s.roster.screen_source_of(&s.own_mri) == Some(101) =>
                {
                    release[1].notify_one();
                    phase = 5;
                }
                5 if !s.share_takeover.awaits_answer() => {
                    assert!(s.local_video.share_live(), "the refusal ended the share");
                    if shown == Shown::AfterTheRefusal {
                        show(s);
                    }
                    phase = 6;
                }
                6 if shown == Shown::Never => {
                    ended = !s.local_video.share_live();
                    return ended;
                }
                // The refused request goes out once more when the roster came too late for it.
                6 if (shown == Shown::BeforeTheRefusal || sent == 3)
                    && !s.share_takeover.awaits_answer() =>
                {
                    let since = *since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_millis(500) {
                        assert!(s.local_video.share_live(), "the visible share ended");
                        return true;
                    }
                }
                _ => {}
            }
            false
        })
        .await;
    assert_eq!(ended, shown == Shown::Never);
    assert_eq!(
        updates.contains(&CallUpdate::Notice(SHARE_REFUSED_NOTICE.into())),
        shown == Shown::Never,
        "the notice that nobody sees the share"
    );
}

#[tokio::test]
async fn a_source_switch_does_not_forget_a_lost_answer() {
    source_switch_after_a_lost_answer(Shown::BeforeTheRefusal).await;
}

#[tokio::test]
async fn a_refusal_waits_for_the_roster_after_a_lost_answer() {
    source_switch_after_a_lost_answer(Shown::AfterTheRefusal).await;
}

#[tokio::test]
async fn a_share_nobody_confirms_ends_after_the_last_resend() {
    source_switch_after_a_lost_answer(Shown::Never).await;
}

/// Both start at once and Teams picks Bo. Our share ends and nothing starts it again.
#[tokio::test]
async fn a_lost_simultaneous_start_is_not_repeated() {
    let mut phase = 0u8;
    let (_, bodies) = run_meeting_share_scenario(false, |s, cb_tx, commands, _, requests| {
        let push = |s: &setup::DriveState, version: u64, more: Value| {
            let mut members = json!({
                "8:orgid:bo": share_member(version, "ep-bo", "leg-bo", "sendonly", 405, Some(1)),
            });
            members
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            cb_tx
                .send(roster_push(
                    s.links.call_id(),
                    1,
                    version,
                    members,
                ))
                .unwrap();
        };
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live()
                && !update_md_bodies(&requests.lock().unwrap()).is_empty() =>
            {
                // Our own request is not in the roster yet.
                push(s, 2, json!({}));
                phase = 2;
            }
            2 if !s.local_video.share_live()
                && update_md_bodies(&requests.lock().unwrap()).len() >= 2 =>
            {
                push(
                    s,
                    3,
                    json!({"8:orgid:other": share_member(3, "ep-o", "leg-o", "recvonly", 500, Some(1))}),
                );
                phase = 3;
            }
            3 if s.roster.members().iter().any(|m| m.mri == "8:orgid:other") => {
                assert!(!s.local_video.share_live());
                assert!(!s.share_takeover.tracks_local_share());
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
    assert_eq!(bodies.len(), 2, "one start and one stop: {bodies:?}");
}

const MEDIA_ANSWER: &str = "https://teams.microsoft.com/media-answer";

/// The other side's offer in a direct call, with its screen share line set to `direction`.
fn direct_offer(answer: &str, direction: &str) -> TrouterCallback {
    let mut sdp = String::new();
    for section in answer.split_inclusive("\r\nm=") {
        let share = section.contains("a=label:applicationsharing-video");
        let mut section = section.replace("setup:active", "setup:actpass");
        if share {
            for old in ["a=sendrecv", "a=sendonly", "a=recvonly", "a=inactive"] {
                section = section.replace(old, "a=share-direction");
            }
            section = section.replace("a=share-direction", &format!("a={direction}"));
        }
        sdp.push_str(&section);
    }
    TrouterCallback {
        request_id: 0,
        content_encoding: None,
        path: String::new(),
        body: json!({
            "mediaRenegotiation": {
                "mediaContent": {"blob": sdp},
                "links": {"mediaAnswer": MEDIA_ANSWER}
            }
        })
        .to_string(),
    }
}

/// Like [`run_meeting_share_scenario`], in a direct call. `step` gets a function that sends an
/// offer of the other side with the given direction of its share line.
async fn run_direct_share_scenario(
    mut step: impl FnMut(
        &mut setup::DriveState,
        &dyn Fn(&str),
        &mpsc::UnboundedSender<CallCommand>,
        &mut Vec<CallUpdate>,
        &Arc<std::sync::Mutex<Vec<String>>>,
    ) -> bool
    + Send,
) -> Vec<CallUpdate> {
    let mut answer = None;
    run_meeting_share_scenario(false, |s, callbacks, commands, updates, requests| {
        let answer = answer.get_or_insert_with(|| {
            s.layout = Layout::OneToOne;
            s.is_meeting = false;
            s.negotiator.answered_incoming(false);
            s.peer_mri = Some("8:orgid:bo".into());
            s.media_links
                .insert("mediaRenegotiation".into(), OFFER.into());
            conference_answer_sdp(s.offered.as_ref().expect("our offer"))
        });
        let path = format!("callAgent/{}/1/call/mediaRenegotiation/", s.links.call_id());
        let offer = |direction: &str| {
            let mut callback = direct_offer(answer, direction);
            callback.path = path.clone();
            callbacks.send(callback).unwrap();
        };
        step(s, &offer, commands, updates, requests)
    })
    .await
    .0
}

fn answered(requests: &Arc<std::sync::Mutex<Vec<String>>>) -> usize {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.contains(MEDIA_ANSWER))
        .count()
}

fn shows_bo(updates: &[CallUpdate]) -> bool {
    updates.contains(&CallUpdate::ScreenShare(Some("8:orgid:bo".into())))
}

fn sends_the_screen(s: &setup::DriveState) -> bool {
    s.local_video.share_line().is_some_and(|line| {
        let encodings = line.sender().parameters().encodings;
        encodings.iter().any(|encoding| encoding.active)
    })
}

/// The screen stops with the click on Hold, before the other side answers. This hold is never
/// answered, so the call goes on and the share with it.
#[tokio::test]
async fn our_hold_pauses_the_direct_share_until_it_fails() {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, _, commands, updates, _| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                assert!(sends_the_screen(s));
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 2;
            }
            2 if s.same_peer.is_some() => {
                assert!(!s.local_hold, "nobody answered yet");
                assert!(s.local_video.share_live(), "the share is only paused");
                assert!(!sends_the_screen(s));
                s.same_peer_deadline = None;
                s.same_peer_grace_until = Some(Instant::now());
                phase = 3;
            }
            3 if updates.contains(&CallUpdate::Notice(HOLD_CHANGE_FAILED_NOTICE.into())) => {
                // This pass undid the hold; the next one lets the share continue.
                phase = 4;
            }
            4 => {
                assert!(s.local_video.share_live());
                assert!(sends_the_screen(s));
                assert!(!updates.contains(&CallUpdate::LocalShare(None)));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// The computer sound of the share follows the share: silent with the click on Hold, on again when
/// nobody answers the hold. A mute alone leaves it on.
#[tokio::test]
async fn our_hold_silences_the_computer_sound_until_it_fails() {
    let sound_on = |s: &setup::DriveState| {
        let audio = s.software_audio.as_ref().expect("computer sound");
        assert!(audio.plan.computer_sound);
        audio.track.enabled()
    };
    let sound_starts = |updates: &[CallUpdate]| {
        let started = |update: &&CallUpdate| **update == CallUpdate::ShareSound(true);
        updates.iter().filter(started).count()
    };
    let mut starts = 0;
    let mut phase = 0u8;
    run_direct_share_scenario(|s, _, commands, updates, _| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                commands.send(CallCommand::SetShareSound(true)).unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() && s.software_audio.is_some() => {
                s.muted = true;
                phase = 2;
            }
            2 => {
                assert!(sound_on(s), "a mute is only for the microphone");
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 3;
            }
            3 if s.same_peer.is_some() => {
                assert!(!sound_on(s), "the hold is on its way");
                // Switched off and on again: a new track in the same hold.
                commands.send(CallCommand::SetShareSound(false)).unwrap();
                commands.send(CallCommand::SetShareSound(true)).unwrap();
                phase = 4;
            }
            4 if updates.contains(&CallUpdate::ShareSound(false)) && s.software_audio.is_some() => {
                assert!(!sound_on(s), "a new track during the hold");
                starts = sound_starts(updates);
                commands
                    .send(CallCommand::SelectInput(DeviceChoice::Device(
                        "other".into(),
                    )))
                    .unwrap();
                phase = 5;
            }
            5 if sound_starts(updates) > starts => {
                assert!(!sound_on(s), "restarted for another microphone");
                s.same_peer_deadline = None;
                s.same_peer_grace_until = Some(Instant::now());
                phase = 6;
            }
            6 if updates.contains(&CallUpdate::Notice(HOLD_CHANGE_FAILED_NOTICE.into())) => {
                phase = 7;
            }
            7 => {
                assert!(s.muted && sound_on(s));
                s.local_hold = true;
                phase = 8;
            }
            8 => {
                assert!(!sound_on(s), "on hold");
                s.local_hold = false;
                phase = 9;
            }
            9 => {
                assert!(sound_on(s), "resumed");
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// Ends the running offer as if nobody had answered it.
fn let_the_offer_expire(s: &mut setup::DriveState) {
    s.same_peer_deadline = None;
    s.same_peer_grace_until = Some(Instant::now());
}

fn change_in_flight(s: &setup::DriveState) -> Option<&Change> {
    s.same_peer.as_ref().map(|pending| &pending.change)
}

/// A click on Hold while our camera start is not answered yet. `resumed` takes it back.
async fn hold_during_a_camera_start(resumed: bool) {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, _, commands, updates, _| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                commands.send(CallCommand::SetCamera(true)).unwrap();
                phase = 1;
            }
            1 if change_in_flight(s) == Some(&Change::Camera(true)) => {
                assert!(sends_the_screen(s) && s.local_video.camera_on());
                commands.send(CallCommand::Hold(true)).unwrap();
                // Wakes the loop once more after the hold.
                commands.send(CallCommand::SetCamera(true)).unwrap();
                phase = 2;
            }
            2 if updates.iter().any(|update| {
                matches!(update, CallUpdate::Notice(text)
                    if text == ON_HOLD_NOTICE || text == CHANGE_RUNNING_NOTICE)
            }) =>
            {
                assert!(!sends_the_screen(s), "the hold waits");
                assert!(!s.local_video.camera_on());
                assert!(updates.contains(&CallUpdate::Notice(ON_HOLD_NOTICE.into())));
                assert_eq!(change_in_flight(s), Some(&Change::Camera(true)));
                if resumed {
                    commands.send(CallCommand::Hold(false)).unwrap();
                }
                phase = 3;
            }
            3 if resumed != s.hold_asked() => {
                let_the_offer_expire(s);
                phase = 4;
            }
            4 if s.same_peer_grace_until.is_none() => {
                assert!(!resumed || !s.hold_asked(), "the hold was taken back");
                if resumed && change_in_flight(s) == Some(&Change::Camera(false)) {
                    // The camera stays off, and the other side has to know.
                    assert!(s.local_video.share_live() && sends_the_screen(s));
                    return true;
                }
                if matches!(change_in_flight(s), Some(Change::Hold { .. })) {
                    assert!(!sends_the_screen(s));
                    return !resumed;
                }
            }
            _ => {}
        }
        false
    })
    .await;
}

#[tokio::test]
async fn a_hold_during_a_camera_start_waits_and_goes_out() {
    hold_during_a_camera_start(false).await;
}

#[tokio::test]
async fn a_resume_cancels_a_hold_that_still_waits() {
    hold_during_a_camera_start(true).await;
}

fn make_direct(s: &mut setup::DriveState) {
    s.layout = Layout::OneToOne;
    s.is_meeting = false;
    s.negotiator.answered_incoming(false);
    s.media_links
        .insert("mediaRenegotiation".into(), OFFER.into());
}

/// The hangup comes while the request of the hold runs, which never finishes.
#[tokio::test]
async fn a_hangup_does_not_wait_for_the_hold_request() {
    let tab = MeetingTab {
        stuck_offers: true,
        ..Default::default()
    };
    run_meeting_share_scenario_with_tab(false, tab, |s, _, commands, _, _| {
        make_direct(s);
        commands.send(CallCommand::Hold(true)).unwrap();
        // The scenario hangs up once the request is out.
        true
    })
    .await;
}

/// An unanswered hold would keep the ICE restart from running until the call ends.
#[tokio::test]
async fn a_hold_waits_for_the_reconnect() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, _, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                queue_connections(
                    &mut s.current,
                    &[
                        PeerConnectionState::Connected,
                        PeerConnectionState::Disconnected,
                    ],
                );
                phase = 1;
            }
            1 if s.reconnect_deadline.is_some() => {
                commands.send(CallCommand::Hold(true)).unwrap();
                // Wakes the loop once more after the hold.
                commands.send(CallCommand::SetCamera(true)).unwrap();
                phase = 2;
            }
            2 if updates.contains(&CallUpdate::Notice(ON_HOLD_NOTICE.into())) => {
                assert_eq!(change_in_flight(s), None);
                assert_eq!(s.hold_requested, Some(true));
                queue_connections(&mut s.current, &[PeerConnectionState::Connected]);
                phase = 3;
            }
            3 => return matches!(change_in_flight(s), Some(Change::Hold { .. })),
            _ => {}
        }
        false
    })
    .await;
}

/// Hold and Resume while a new peer is set up, then the camera on again: it stays on.
#[tokio::test]
async fn a_cancelled_hold_keeps_a_camera_that_was_turned_on_again() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, _, _, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                s.hold_requested = Some(false);
                s.camera_stop_untold = true;
                assert!(s.local_video.preview_camera(&s.camera_choice).is_ok());
                assert!(s.local_video.camera_previewing());
                updates.clear();
                phase = 1;
            }
            _ if s.hold_requested.is_some() => {}
            // The camera would go off in the pass after the wish is used up.
            1..=3 => phase += 1,
            _ => {
                assert!(s.local_video.camera_previewing());
                assert!(!updates.contains(&CallUpdate::Camera(false)));
                return true;
            }
        }
        false
    })
    .await;
}

/// Sound of the other person, which this harness does not receive.
fn hear_the_other_side(s: &mut setup::DriveState) {
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

    let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 100);
    s.remote_audio = Some(s.factory.create_audio_track("other-side", source));
}

fn hears_the_other_side(s: &setup::DriveState) -> bool {
    s.remote_audio.as_ref().expect("their sound").enabled()
}

fn shown_holds(updates: &[CallUpdate]) -> Vec<HoldState> {
    let hold = |update: &CallUpdate| match update {
        CallUpdate::Hold(hold) => Some(*hold),
        _ => None,
    };
    updates.iter().filter_map(hold).collect()
}

/// Hold while our camera start is not answered: the window shows it at once, so the next click is
/// a Resume, and that one takes the hold back.
#[tokio::test]
async fn a_waiting_hold_shows_at_once_and_can_be_taken_back() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, _, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                hear_the_other_side(s);
                commands.send(CallCommand::SetCamera(true)).unwrap();
                phase = 1;
            }
            1 if change_in_flight(s) == Some(&Change::Camera(true)) => {
                assert!(hears_the_other_side(s) && shown_holds(updates).is_empty());
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 2;
            }
            2 if shown_holds(updates) == [HoldState::Local] => {
                assert_eq!(change_in_flight(s), Some(&Change::Camera(true)));
                assert!(!hears_the_other_side(s));
                commands.send(CallCommand::Hold(false)).unwrap();
                phase = 3;
            }
            3 if shown_holds(updates) == [HoldState::Local, HoldState::Active] => {
                assert_eq!(change_in_flight(s), Some(&Change::Camera(true)));
                assert!(hears_the_other_side(s));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// Nobody answers the hold: it shows from the click until it fails.
#[tokio::test]
async fn a_hold_that_fails_shows_until_then() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, _, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                hear_the_other_side(s);
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 1;
            }
            1 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => phase = 2,
            2 if shown_holds(updates) == [HoldState::Local] => {
                assert!(!s.local_hold && !hears_the_other_side(s));
                let_the_offer_expire(s);
                phase = 3;
            }
            3 if shown_holds(updates) == [HoldState::Local, HoldState::Active] => {
                assert!(updates.contains(&CallUpdate::Notice(HOLD_CHANGE_FAILED_NOTICE.into())));
                assert!(hears_the_other_side(s));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// An offer of Teams for a new peer (`escalation`), or a later one for the same new peer.
fn offer_of_teams(
    s: &setup::DriveState,
    callbacks: &mpsc::UnboundedSender<TrouterCallback>,
    escalation: bool,
) {
    let lines = conference_answer_sdp(s.offered.as_ref().expect("our offer"));
    let mut offer = direct_offer(&lines, "sendrecv");
    let mut body: Value = serde_json::from_str(&offer.body).unwrap();
    body["mediaRenegotiation"]["mediaContent"]["escalationOccurring"] = json!(escalation);
    offer.body = body.to_string();
    offer.path = format!("callAgent/{}/1/call/mediaRenegotiation/", s.links.call_id());
    callbacks.send(offer).unwrap();
}

/// Whether the new peer has the screen before it takes over.
fn new_peer_has_the_screen(s: &setup::DriveState) -> bool {
    let screen = s.local_video.share_track().id();
    let senders = s.next.as_ref().expect("a new peer").session.peer.senders();
    senders.iter().any(|sender| {
        matches!(sender.track(), Some(MediaStreamTrack::Video(track)) if track.id() == screen)
    })
}

fn new_peer_takes_over(s: &mut setup::DriveState) {
    let next = s.next.as_mut().expect("a new peer");
    next.connected = true;
    next.retargeted = true;
}

/// Teams moves the call to a new peer while our Hold waits. Its second offer attaches the screen
/// there, before or after the click.
async fn hold_while_teams_moves_the_call(offered_before_the_click: bool) {
    let mut phase = if offered_before_the_click { 10u8 } else { 20 };
    let mut answers = 0;
    let mut shared = false;
    run_meeting_share_scenario(false, |s, callbacks, commands, _, requests| {
        if !shared {
            make_direct(s);
            commands
                .send(CallCommand::StartShare(share_source()))
                .unwrap();
            shared = true;
            return false;
        }
        let new_peer = s.next.as_ref().is_some_and(|next| next.answered.is_some());
        match phase {
            10 | 20 if s.local_video.share_live() => {
                offer_of_teams(s, callbacks, true);
                phase += 1;
            }
            11 if new_peer => {
                answers = answered(requests);
                offer_of_teams(s, callbacks, false);
                phase = 12;
            }
            12 if answered(requests) > answers => {
                assert!(new_peer_has_the_screen(s), "without a hold");
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 13;
            }
            // The click is handled in the pass before, the peers follow at the start of this one.
            13 if s.hold_requested == Some(true) => phase = 30,
            21 if new_peer => {
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 22;
            }
            22 if s.hold_requested == Some(true) => {
                answers = answered(requests);
                offer_of_teams(s, callbacks, false);
                phase = 23;
            }
            23 if answered(requests) > answers => {
                // Before the loop looks after the new peer again: the answer itself left it off.
                assert!(!new_peer_has_the_screen(s), "the answer during the hold");
                phase = 30;
            }
            30 => {
                assert!(!new_peer_has_the_screen(s), "the hold waits");
                assert!(!sends_the_screen(s));
                if offered_before_the_click {
                    commands.send(CallCommand::Hold(false)).unwrap();
                    phase = 31;
                } else {
                    new_peer_takes_over(s);
                    phase = 40;
                }
            }
            31 if !s.hold_asked() => {
                new_peer_takes_over(s);
                phase = 50;
            }
            40 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                assert_eq!(s.layout, Layout::Conference);
                assert!(s.local_video.share_live() && s.local_video.has_share_line());
                assert!(!sends_the_screen(s));
                return true;
            }
            50 if s.layout == Layout::Conference => {
                assert!(s.local_video.share_live() && sends_the_screen(s), "resumed");
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

#[tokio::test]
async fn a_new_peer_does_not_get_the_screen_while_a_hold_waits() {
    hold_while_teams_moves_the_call(false).await;
}

#[tokio::test]
async fn a_new_peer_loses_the_screen_with_the_click_on_hold() {
    hold_while_teams_moves_the_call(true).await;
}

/// The computer sound could not start before. With the new peer it starts, in the middle of a hold.
#[tokio::test]
async fn sound_that_starts_with_a_new_peer_is_off_while_a_hold_waits() {
    let mut phase = 0u8;
    let mut answers = 0;
    run_meeting_share_scenario(false, |s, callbacks, commands, _, requests| {
        match phase {
            0 => {
                make_direct(s);
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                commands.send(CallCommand::SetShareSound(true)).unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() && s.software_audio.is_some() => {
                offer_of_teams(s, callbacks, true);
                phase = 2;
            }
            2 if s.next.as_ref().is_some_and(|next| next.answered.is_some()) => {
                answers = answered(requests);
                offer_of_teams(s, callbacks, false);
                phase = 3;
            }
            3 if answered(requests) > answers => {
                s.software_audio = None;
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 4;
            }
            // Sound starts with a new peer only when its remote sound is there.
            4 if s.hold_requested == Some(true)
                && s.next
                    .as_ref()
                    .is_some_and(|next| next.remote_audio.is_some()) =>
            {
                assert!(s.software_audio.is_none());
                new_peer_takes_over(s);
                phase = 5;
            }
            5 if s.layout == Layout::Conference => {
                // The hold request went out in the same pass, before the loop silences again.
                assert!(matches!(change_in_flight(s), Some(Change::Hold { .. })));
                let audio = s.software_audio.as_ref().expect("started");
                assert!(!audio.track.enabled());
                assert!(!hears_the_other_side(s), "on hold");
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// The other side accepts the offer that runs.
fn accept_the_offer(s: &setup::DriveState, callbacks: &mpsc::UnboundedSender<TrouterCallback>) {
    answer_the_offer(s, callbacks, accepting_sdp);
}

fn answer_the_offer(
    s: &setup::DriveState,
    callbacks: &mpsc::UnboundedSender<TrouterCallback>,
    answer: impl Fn(&str) -> String,
) {
    let pending = s.same_peer.as_ref().expect("an offer runs");
    let tag = pending.reply_tags.first().map_or("1", String::as_str);
    callbacks
        .send(TrouterCallback {
            request_id: 0,
            content_encoding: None,
            path: format!("callAgent/{}/{tag}/call/mediaAnswer/", s.links.call_id()),
            body: json!({"mediaAnswer": {
                "mediaContent": {"blob": answer(&pending.signaled.sdp)},
                "links": {}
            }})
            .to_string(),
        })
        .unwrap();
}

/// Back to the first call of a consult before the other side has answered the hold.
#[tokio::test]
async fn a_resume_before_the_hold_is_answered_is_sent_afterwards() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, callbacks, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 1;
            }
            1 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                commands.send(CallCommand::Hold(false)).unwrap();
                phase = 2;
            }
            2 if s.hold_requested == Some(false) => {
                accept_the_offer(s, callbacks);
                phase = 3;
            }
            3 if updates.contains(&CallUpdate::Hold(HoldState::Local)) => phase = 4,
            _ => {}
        }
        if phase == 4 && change_in_flight(s) == Some(&Change::Resume) {
            assert!(s.local_hold, "until the other side answers");
            s.local_hold = false;
            return true;
        }
        false
    })
    .await;
}

/// During our hold the other side sends an inactive offer. Only its answer to our Resume says
/// whether it mirrored our hold or holds the call too.
#[tokio::test]
async fn after_our_resume_the_answer_says_whether_the_other_side_holds() {
    for both_hold in [false, true] {
        let mut phase = 0u8;
        let mut seen = 0;
        run_meeting_share_scenario(false, |s, callbacks, commands, updates, requests| {
            match phase {
                0 => {
                    make_direct(s);
                    commands.send(CallCommand::Hold(true)).unwrap();
                    phase = 1;
                }
                1 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                    accept_the_offer(s, callbacks);
                    phase = 2;
                }
                2 if s.local_hold => {
                    let ours = conference_answer_sdp(s.offered.as_ref().expect("our offer"));
                    let mut offer = direct_offer(&crate::hold::all_inactive(&ours), "inactive");
                    offer.path =
                        format!("callAgent/{}/1/call/mediaRenegotiation/", s.links.call_id());
                    callbacks.send(offer).unwrap();
                    phase = 3;
                }
                3 if answered(requests) == 1 => {
                    assert!(s.remote_hold, "the offer alone looks like a hold");
                    commands.send(CallCommand::Hold(false)).unwrap();
                    phase = 4;
                }
                4 if change_in_flight(s) == Some(&Change::Resume) => {
                    seen = updates.len();
                    answer_the_offer(s, callbacks, |offer| {
                        let accepted = accepting_sdp(offer);
                        if both_hold {
                            crate::hold::all_inactive(&accepted)
                        } else {
                            accepted
                        }
                    });
                    phase = 5;
                }
                5 if !s.local_hold => {
                    let shown: Vec<_> = updates[seen..]
                        .iter()
                        .filter_map(|update| match update {
                            CallUpdate::Hold(hold) => Some(*hold),
                            _ => None,
                        })
                        .collect();
                    let expected = if both_hold {
                        HoldState::Remote
                    } else {
                        HoldState::Active
                    };
                    assert_eq!(shown, [expected]);
                    return true;
                }
                _ => {}
            }
            false
        })
        .await;
    }
}

/// Our camera start is accepted after the click on Hold: the camera stays off and shows as off.
#[tokio::test]
async fn an_accepted_camera_start_stays_off_while_a_hold_waits() {
    let mut phase = 0u8;
    let mut seen = 0;
    run_meeting_share_scenario(false, |s, callbacks, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                commands.send(CallCommand::SetCamera(true)).unwrap();
                phase = 1;
            }
            1 if change_in_flight(s) == Some(&Change::Camera(true)) => {
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 2;
            }
            2 if s.hold_requested == Some(true) => {
                assert!(!s.local_video.camera_on());
                seen = updates.len();
                accept_the_offer(s, callbacks);
                phase = 3;
            }
            3 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                assert!(updates[seen..].contains(&CallUpdate::Camera(false)));
                assert!(!updates[seen..].contains(&CallUpdate::Camera(true)));
                assert!(!s.local_video.camera_on());
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

enum HoldEnd {
    RequestFails,
    NoAnswer,
    Accepted,
}

/// The click on Hold turned the camera off. The other side learns it from the hold, or from an
/// offer of its own when the hold fails.
async fn camera_stopped_by_a_hold(end: HoldEnd) {
    let tab = MeetingTab {
        first_offer_fails: matches!(end, HoldEnd::RequestFails),
        ..Default::default()
    };
    let mut phase = 0u8;
    run_meeting_share_scenario_with_tab(false, tab, |s, callbacks, commands, updates, _| {
        match phase {
            0 => {
                commands.send(CallCommand::SetCamera(true)).unwrap();
                phase = 1;
            }
            1 if s.local_video.camera_on() => {
                make_direct(s);
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 2;
            }
            2 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                assert!(!matches!(end, HoldEnd::RequestFails));
                assert!(!s.local_video.camera_on() && s.camera_stop_untold);
                if matches!(end, HoldEnd::Accepted) {
                    accept_the_offer(s, callbacks);
                } else {
                    let_the_offer_expire(s);
                }
                phase = 3;
            }
            2 if updates.contains(&CallUpdate::Notice(HOLD_FAILED_NOTICE.into())) => phase = 3,
            3 if s.local_hold => {
                assert!(matches!(end, HoldEnd::Accepted) && !s.camera_stop_untold);
                return true;
            }
            3 if change_in_flight(s) == Some(&Change::Camera(false)) => {
                assert!(!matches!(end, HoldEnd::Accepted) && !s.camera_stop_untold);
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// The hold request fails while the next click already waits: that click counts, not the camera
/// stop that the failed hold still owes.
async fn click_during_a_failing_hold(click: CallCommand) {
    let tab = MeetingTab {
        first_offer_fails: true,
        ..Default::default()
    };
    let mut click = Some(click);
    let mut started = false;
    run_meeting_share_scenario_with_tab(false, tab, |s, _, commands, updates, _| {
        if !started {
            commands.send(CallCommand::SetCamera(true)).unwrap();
            started = true;
        } else if s.local_video.camera_on()
            && let Some(click) = click.take()
        {
            make_direct(s);
            updates.clear();
            commands.send(CallCommand::Hold(true)).unwrap();
            commands.send(click).unwrap();
        } else if let Some(change) = change_in_flight(s) {
            assert!(updates.contains(&CallUpdate::Notice(HOLD_FAILED_NOTICE.into())));
            for refused in [ON_HOLD_NOTICE, CHANGE_RUNNING_NOTICE] {
                assert!(!updates.contains(&CallUpdate::Notice(refused.into())));
            }
            match change {
                Change::Camera(true) => assert!(s.local_video.camera_on()),
                Change::Hold { .. } => assert!(s.camera_stop_untold, "still owed"),
                other => panic!("{other:?} went out first"),
            }
            return true;
        }
        false
    })
    .await;
}

#[tokio::test]
async fn a_camera_start_during_a_failing_hold_is_not_refused() {
    click_during_a_failing_hold(CallCommand::SetCamera(true)).await;
}

#[tokio::test]
async fn a_second_hold_during_a_failing_hold_still_owes_the_camera_stop() {
    click_during_a_failing_hold(CallCommand::Hold(true)).await;
}

#[tokio::test]
async fn a_failed_hold_request_still_tells_that_the_camera_is_off() {
    camera_stopped_by_a_hold(HoldEnd::RequestFails).await;
}

#[tokio::test]
async fn an_unanswered_hold_still_tells_that_the_camera_is_off() {
    camera_stopped_by_a_hold(HoldEnd::NoAnswer).await;
}

#[tokio::test]
async fn an_accepted_hold_has_told_that_the_camera_is_off() {
    camera_stopped_by_a_hold(HoldEnd::Accepted).await;
}

/// Teams moves the call to a new peer during the hold: its first answer must not carry the screen.
#[tokio::test]
async fn the_first_answer_on_a_new_peer_never_has_the_screen() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, callbacks, commands, _, _| {
        match phase {
            0 => {
                make_direct(s);
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                s.local_hold = true;
                offer_of_teams(s, callbacks, true);
                phase = 2;
            }
            // Before the loop looks after the new peer: the answer itself left it off.
            2 if s.next.as_ref().is_some_and(|next| next.answered.is_some()) => {
                assert!(!new_peer_has_the_screen(s));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// A share that libwebrtc does not let continue after Resume ends, instead of showing as live
/// while nothing arrives.
#[tokio::test]
async fn a_share_that_cannot_continue_after_our_hold_ends_with_a_notice() {
    share_that_cannot_continue(false).await;
}

/// The request that withdraws the share never finishes.
#[tokio::test]
async fn a_hangup_does_not_wait_for_a_share_that_cannot_continue() {
    share_that_cannot_continue(true).await;
}

async fn share_that_cannot_continue(stuck_offers: bool) {
    // A sender that is off and refuses changes, because the offer with it was rolled back.
    let factory = devices::shared_factory();
    let other = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let line = add_share_line(&other, &factory).unwrap();
    LocalVideo::set_sender_active(&line.sender(), false).unwrap();
    let offer = other.create_offer(OfferOptions::default()).await.unwrap();
    other.set_local_description(offer).await.unwrap();
    rollback_offer(&other).await;
    assert!(LocalVideo::set_sender_active(&line.sender(), true).is_err());

    let mut phase = 0u8;
    let tab = MeetingTab {
        stuck_offers,
        ..Default::default()
    };
    let mut step = |s: &mut setup::DriveState,
                    commands: &mpsc::UnboundedSender<CallCommand>,
                    updates: &mut Vec<CallUpdate>| {
        match phase {
            0 => {
                make_direct(s);
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                s.local_video.add_share_line(line.clone(), None).unwrap();
                updates.clear();
                s.local_hold = true;
                phase = 2;
            }
            2 => {
                assert!(s.local_video.share_live());
                s.local_hold = false;
                phase = 3;
            }
            3 if !s.local_video.share_live() => {
                assert!(updates.contains(&CallUpdate::LocalShare(None)));
                // The scenario hangs up once the stuck request is out.
                return stuck_offers || change_in_flight(s) == Some(&Change::Share(false));
            }
            _ => {}
        }
        false
    };
    let (updates, _) =
        run_meeting_share_scenario_with_tab(false, tab, |s, _, commands, updates, _| {
            step(s, commands, updates)
        })
        .await;
    other.close();
    assert!(updates.iter().any(
        |update| matches!(update, CallUpdate::Notice(text) if text.starts_with(SHARING_START_NOTICE))
    ));
}

/// Paused for the whole hold, and on again with the end of it.
#[tokio::test]
async fn the_direct_share_continues_when_our_hold_ends() {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, _, commands, _, _| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                s.local_hold = true;
                phase = 2;
            }
            2 => {
                assert!(!sends_the_screen(s));
                s.local_hold = false;
                phase = 3;
            }
            3 => {
                assert!(s.local_video.share_live() && sends_the_screen(s));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

async fn direct_takeover(own_hold: bool) {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, offer, commands, updates, _| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                s.local_hold = own_hold;
                offer("sendonly");
                phase = 2;
            }
            2 if shows_bo(updates) => {
                assert!(!s.local_video.share_live());
                assert!(updates.contains(&CallUpdate::LocalShare(None)));
                s.local_hold = false;
                phase = 3;
            }
            3 => {
                assert!(!s.local_video.share_live() && !sends_the_screen(s));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

#[tokio::test]
async fn a_direct_call_hands_the_presentation_over() {
    direct_takeover(false).await;
}

#[tokio::test]
async fn a_direct_call_hands_the_presentation_over_during_our_hold() {
    direct_takeover(true).await;
}

#[tokio::test]
async fn an_offer_that_mirrors_our_hold_keeps_the_direct_share() {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, offer, commands, updates, requests| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                s.local_hold = true;
                offer("inactive");
                phase = 2;
            }
            2 if answered(requests) == 1 => {
                assert!(s.local_video.share_live(), "Resume offers it again");
                assert!(!updates.contains(&CallUpdate::LocalShare(None)));
                s.local_hold = false;
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// Their offer mirrors our hold first, and then they start to present.
#[tokio::test]
async fn a_start_after_the_mirrored_hold_still_takes_over() {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, offer, commands, updates, requests| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                s.local_hold = true;
                offer("inactive");
                phase = 2;
            }
            2 if answered(requests) == 1 => {
                assert!(s.local_video.share_live());
                offer("sendonly");
                phase = 3;
            }
            3 if shows_bo(updates) => {
                assert!(!s.local_video.share_live(), "Resume must not take it back");
                assert!(updates.contains(&CallUpdate::LocalShare(None)));
                s.local_hold = false;
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// Starts a share in a direct call and lets an offer of the other side cross it.
async fn crossing_direct_start(
    crossing: &'static str,
    mut then: impl FnMut(
        &mut setup::DriveState,
        &mpsc::UnboundedSender<CallCommand>,
        &mut Vec<CallUpdate>,
    ) -> bool
    + Send,
) -> Vec<CallUpdate> {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, offer, commands, updates, requests| {
        match phase {
            0 => {
                offer("inactive");
                phase = 1;
            }
            1 if answered(requests) == 1 && !s.local_video.share_sending() => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 2;
            }
            2 if s
                .same_peer
                .as_ref()
                .is_some_and(|pending| pending.change == Change::Share(true)) =>
            {
                offer(crossing);
                phase = 3;
            }
            3 if answered(requests) == 2 => {
                phase = 4;
                return then(s, commands, updates);
            }
            4 => return then(s, commands, updates),
            _ => {}
        }
        false
    })
    .await
}

#[tokio::test]
async fn a_lost_simultaneous_start_in_a_direct_call_is_not_repeated() {
    crossing_direct_start("sendonly", |s, _, updates| {
        if !shows_bo(updates) {
            return false;
        }
        assert!(!s.local_video.share_live());
        assert!(s.glare_resend.is_none(), "our start goes out again");
        true
    })
    .await;
}

#[tokio::test]
async fn stop_works_while_a_direct_start_waits_to_go_out_again() {
    let mut stopped = false;
    let updates = crossing_direct_start("inactive", |s, commands, _| {
        if !stopped {
            assert!(s.local_video.share_live());
            assert!(s.glare_resend.is_some());
            commands.send(CallCommand::StopShare).unwrap();
            stopped = true;
            return false;
        }
        if s.local_video.share_live() {
            return false;
        }
        assert!(s.glare_resend.is_none());
        true
    })
    .await;
    assert!(updates.contains(&CallUpdate::LocalShare(None)));
}

/// The capture can end while our own start still waits for its answer.
#[tokio::test]
async fn a_lost_capture_ends_a_direct_share_that_is_still_starting() {
    let mut phase = 0u8;
    let offers = |requests: &Arc<std::sync::Mutex<Vec<String>>>| {
        let requests = requests.lock().unwrap();
        requests.iter().filter(|line| line.contains(OFFER)).count()
    };
    let updates = run_direct_share_scenario(|s, offer, commands, updates, requests| {
        match phase {
            0 => {
                offer("inactive");
                phase = 1;
            }
            1 if answered(requests) == 1 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 2;
            }
            2 if s.same_peer.is_some() => {
                assert!(s.local_video.share_live());
                let generation = s.local_video.share_generation();
                commands.send(CallCommand::ShareLost(generation)).unwrap();
                phase = 3;
            }
            3 if !s.local_video.sharing() => {
                assert!(updates.contains(&CallUpdate::LocalShare(None)));
                assert_eq!(offers(requests), 1, "the start is still open");
                offer("inactive");
                phase = 4;
            }
            4 if offers(requests) == 2 => {
                assert!(!s.local_video.sharing());
                assert!(!s.deferred_changes.contains(&Change::Share(false)));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
    for notice in [CHANGE_RUNNING_NOTICE, SHARE_REFUSED_NOTICE] {
        assert!(!updates.contains(&CallUpdate::Notice(notice.into())));
    }
}

#[tokio::test]
async fn a_lost_capture_does_not_end_the_share_that_followed_it() {
    let mut phase = 0u8;
    run_direct_share_scenario(|s, _, commands, _, _| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if s.local_video.share_live() => {
                let earlier = s.local_video.share_generation().wrapping_sub(1);
                commands.send(CallCommand::ShareLost(earlier)).unwrap();
                commands.send(CallCommand::SetShareSound(true)).unwrap();
                s.share_sound_wanted = false;
                phase = 2;
            }
            2 if s.share_sound_wanted => {
                assert!(s.local_video.share_live());
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// Runs a share that the mixer accepted and hands it to `then`.
async fn accepted_share(
    mut then: impl FnMut(
        &mut setup::DriveState,
        &mpsc::UnboundedSender<TrouterCallback>,
        &mpsc::UnboundedSender<CallCommand>,
        &mut Vec<CallUpdate>,
        &Arc<std::sync::Mutex<Vec<String>>>,
    ) -> bool
    + Send,
) -> Vec<Value> {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, callbacks, commands, updates, requests| {
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if !update_md_bodies(&requests.lock().unwrap()).is_empty()
                && !s.share_takeover.awaits_answer()
                && s.local_video.share_sending() =>
            {
                phase = 2;
                return then(s, callbacks, commands, updates, requests);
            }
            2 => return then(s, callbacks, commands, updates, requests),
            _ => {}
        }
        false
    })
    .await
    .1
}

/// A direct call can move to the mixer with the answer that a stop waited for.
#[tokio::test]
async fn a_waiting_stop_reaches_the_mixer_after_its_answer() {
    let mut stopped = false;
    let bodies = accepted_share(|s, _, _, _, requests| {
        if !stopped {
            s.local_video.stop_share();
            s.deferred_changes.push(Change::Share(false));
            stopped = true;
            return false;
        }
        if update_md_bodies(&requests.lock().unwrap()).len() < 2 {
            return false;
        }
        assert!(!s.deferred_changes.contains(&Change::Share(false)));
        true
    })
    .await;
    assert!(bodies[1].to_string().contains("recvonly"), "{}", bodies[1]);
}

#[tokio::test]
async fn a_new_share_waits_while_the_lost_one_is_withdrawn() {
    let mut lost = false;
    accepted_share(|s, _, commands, updates, _| {
        if !lost {
            s.layout = Layout::OneToOne;
            s.negotiator.answered_incoming(false);
            s.glare_resend = Some(GlareResend {
                change: Change::Camera(false),
                reply_tags: Vec::new(),
                at: Instant::now() + Duration::from_secs(300),
            });
            let generation = s.local_video.share_generation();
            commands.send(CallCommand::ShareLost(generation)).unwrap();
            commands
                .send(CallCommand::StartShare(share_source()))
                .unwrap();
            lost = true;
            return false;
        }
        if !updates.contains(&CallUpdate::Notice(CHANGE_RUNNING_NOTICE.into())) {
            return false;
        }
        assert!(!s.local_video.sharing());
        s.glare_resend = None;
        true
    })
    .await;
}

/// The direct peer keeps our line when the server's move to the mixer fails.
#[tokio::test]
async fn a_capture_lost_during_a_server_escalation_keeps_the_stop_for_the_direct_peer() {
    let mut phase = 0u8;
    let mut answer = None;
    accepted_share(|s, callbacks, commands, _, _| {
        let answer: &mut String = answer
            .get_or_insert_with(|| conference_answer_sdp(s.offered.as_ref().expect("our offer")));
        match phase {
            0 => {
                s.layout = Layout::OneToOne;
                s.is_meeting = false;
                s.negotiator.answered_incoming(false);
                let mut callback = direct_offer(answer, "inactive");
                let mut body: Value = serde_json::from_str(&callback.body).unwrap();
                body["mediaRenegotiation"]["mediaContent"]["newOffer"] = json!(true);
                body["mediaRenegotiation"]["mediaContent"]["escalationOccurring"] = json!(true);
                callback.body = body.to_string();
                callback.path =
                    format!("callAgent/{}/1/call/mediaRenegotiation/", s.links.call_id());
                callbacks.send(callback).unwrap();
                phase = 1;
            }
            1 if s.next.is_some() => {
                let generation = s.local_video.share_generation();
                commands.send(CallCommand::ShareLost(generation)).unwrap();
                phase = 2;
            }
            2 if !s.local_video.sharing() => {
                assert!(s.next.is_some());
                assert!(s.deferred_changes.contains(&Change::Share(false)));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// A new link of the mixer must not swallow a stop it has not accepted yet.
#[tokio::test]
async fn a_stop_survives_a_new_link_of_the_mixer() {
    const NEW_LINK: &str = "https://teams.microsoft.com/new-md";
    let release = Arc::new(tokio::sync::Notify::new());
    let tab = MeetingTab {
        gated_md: vec![Arc::new(GatedMd {
            request_id: 3,
            status: 200,
            body: json!({}),
            release,
        })],
        ..Default::default()
    };
    let mut phase = 0u8;
    run_meeting_share_scenario_with_tab(false, tab, |s, callbacks, commands, _, requests| {
        let sent = update_md_bodies(&requests.lock().unwrap()).len();
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if sent == 1 && !s.share_takeover.awaits_answer() => {
                commands.send(CallCommand::StopShare).unwrap();
                phase = 2;
            }
            2 if sent == 2 => {
                s.current.pending_acks = vec![PendingAnswerAck::new("1")];
                callbacks
                    .send(TrouterCallback {
                        request_id: 0,
                        content_encoding: None,
                        path: format!(
                            "callAgent/{}/1/call/mediaAcknowledgement/",
                            s.links.call_id()
                        ),
                        body: json!({"mediaAcknowledgement": {
                            "links": {"updateMediaDescriptions": NEW_LINK}
                        }})
                        .to_string(),
                    })
                    .unwrap();
                phase = 3;
            }
            3 => {
                return requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|request| request.contains(NEW_LINK) && request.contains("recvonly"));
            }
            _ => {}
        }
        false
    })
    .await;
}

/// The response to our answer can name a new link too. A start that is still under way goes there.
#[tokio::test]
async fn a_start_survives_a_new_link_after_our_answer() {
    const NEW_LINK: &str = "https://teams.microsoft.com/new-md";
    let release = Arc::new(tokio::sync::Notify::new());
    let tab = MeetingTab {
        gated_md: vec![Arc::new(GatedMd {
            request_id: 2,
            status: 200,
            body: json!({}),
            release: release.clone(),
        })],
        answer_md_link: Some(NEW_LINK),
        ..Default::default()
    };
    let mut phase = 0u8;
    run_meeting_share_scenario_with_tab(false, tab, |s, callbacks, commands, _, requests| {
        let requests = requests.lock().unwrap();
        match phase {
            0 => {
                commands
                    .send(CallCommand::StartShare(share_source()))
                    .unwrap();
                phase = 1;
            }
            1 if !update_md_bodies(&requests).is_empty() => {
                let answer = conference_answer_sdp(s.offered.as_ref().expect("meeting offer"));
                let mut offer = direct_offer(&answer, "sendrecv");
                offer.path = format!("callAgent/{}/1/call/mediaRenegotiation/", s.links.call_id());
                // The page sends one request at a time, so the answer waits for the start. The
                // start must stay open until the offer is being handled: accepted before, it has
                // nothing left to send to the new link.
                let peer = s.current.peer.clone();
                let remote = move || {
                    peer.current_remote_description()
                        .map(|description| description.to_string())
                };
                let before = remote();
                callbacks.send(offer).unwrap();
                let release = release.clone();
                tokio::spawn(async move {
                    while remote() == before {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    release.notify_one();
                });
                phase = 2;
            }
            2 => {
                return requests
                    .iter()
                    .any(|request| request.contains(NEW_LINK) && request.contains("sendonly"));
            }
            _ => {}
        }
        false
    })
    .await;
}

#[tokio::test]
async fn direct_hold_for_switch_keeps_local_isolation_until_resumed() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, _, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                s.remote_set = true;
                commands.send(CallCommand::HoldForSwitch).unwrap();
                phase = 1;
            }
            1 if updates.contains(&CallUpdate::HeldForSwitch) => {
                assert!(s.switch_held);
                assert!(updates.contains(&CallUpdate::Hold(HoldState::Local)));
                // Simulate a failed/rejected signaling hold offer leaving local_hold false.
                s.hold_requested = None;
                s.same_peer = None;
                s.local_hold = false;
                updates.clear();
                phase = 2;
            }
            2 => {
                // Local isolation stays on despite local_hold being false.
                assert!(s.switch_held);
                assert!(!updates.contains(&CallUpdate::Hold(HoldState::Active)));
                commands.send(CallCommand::Hold(false)).unwrap();
                phase = 3;
            }
            3 if !s.switch_held => {
                assert!(updates.contains(&CallUpdate::Hold(HoldState::Active)));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// After a direct switch-hold offer fails, `sync_direct_hold` defers `SetCamera(false)` to tell
/// the remote side the camera is off. That stop-only offer must run while `switch_held` keeps
/// local audio isolation intact.
#[tokio::test]
async fn direct_switch_hold_allows_camera_stop_fallback_offer() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, _, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                commands.send(CallCommand::HoldForSwitch).unwrap();
                phase = 1;
            }
            1 if updates.contains(&CallUpdate::HeldForSwitch) => {
                // Simulate a failed switch-hold offer leaving local_hold false while the
                // camera stop notification is still owed to the remote peer.
                s.hold_requested = None;
                s.same_peer = None;
                s.local_hold = false;
                s.camera_stop_untold = true;
                updates.clear();
                phase = 2;
            }
            2 if change_in_flight(s) == Some(&Change::Camera(false)) => {
                assert!(!s.camera_stop_untold);
                assert!(s.switch_held);
                assert!(!s.track.enabled(), "the parked call stays silent");
                assert!(!updates.contains(&CallUpdate::Notice(ON_HOLD_NOTICE.into())));
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

/// The user resumes the call and switches to another one before the resume is answered.
#[tokio::test]
async fn a_late_resume_answer_does_not_open_a_call_parked_for_a_switch() {
    let mut phase = 0u8;
    run_meeting_share_scenario(false, |s, callbacks, commands, updates, _| {
        match phase {
            0 => {
                make_direct(s);
                commands
                    .send(CallCommand::Mute(MuteCommand::Unmute))
                    .unwrap();
                phase = 1;
            }
            1 if s.track.enabled() => {
                commands.send(CallCommand::Hold(true)).unwrap();
                phase = 2;
            }
            2 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                accept_the_offer(s, callbacks);
                phase = 3;
            }
            3 if s.local_hold && s.same_peer.is_none() => {
                commands.send(CallCommand::Hold(false)).unwrap();
                phase = 4;
            }
            4 if change_in_flight(s) == Some(&Change::Resume) => {
                commands.send(CallCommand::HoldForSwitch).unwrap();
                phase = 5;
            }
            5 if updates.contains(&CallUpdate::HeldForSwitch) => {
                assert!(!s.track.enabled());
                accept_the_offer(s, callbacks);
                phase = 6;
            }
            6 if !s.local_hold => {
                assert!(!s.track.enabled(), "the parked call stays silent");
                assert!(s.switch_held);
                // A mute and an unmute of the parked call do not open it either.
                commands
                    .send(CallCommand::Mute(MuteCommand::Unmute))
                    .unwrap();
                phase = 7;
            }
            7 if matches!(change_in_flight(s), Some(Change::Hold { .. })) => {
                assert!(!s.track.enabled());
                accept_the_offer(s, callbacks);
                phase = 8;
            }
            8 if s.local_hold => {
                assert!(!s.track.enabled());
                assert!(!s.switch_held, "the accepted hold took over");
                return true;
            }
            _ => {}
        }
        false
    })
    .await;
}

#[tokio::test]
async fn direct_hold_for_switch_cancel_before_remote_set_clears_hold() {
    hold_and_resume_before_remote_set(CallCommand::HoldForSwitch).await;
}

#[tokio::test]
async fn direct_hold_before_remote_set_waits_until_it_is_resumed() {
    hold_and_resume_before_remote_set(CallCommand::Hold(true)).await;
}

async fn hold_and_resume_before_remote_set(hold: CallCommand) {
    let for_switch = matches!(hold, CallCommand::HoldForSwitch);
    let mut hold = Some(hold);
    let tab = Arc::new(MeetingTab::default());
    let session = Session::with_transport(
        tab,
        SessionConfig {
            native_http: false,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (engine, _events, _stop) = CallEngine::with_endpoint(
        session.clone(),
        session,
        EngineConfig::default(),
        crate::signaling::SelfIdentity {
            object_id: "local".into(),
            display_name: "Demo".into(),
        },
        endpoint("before"),
        Liveness::default(),
        None,
        crate::signaling::EPCONV_URL,
    );
    let options = CallOptions {
        audio: AudioMode::Silence,
        video: VideoMode::Pattern,
        relay_host: "127.0.0.1".into(),
        reconnect_window: Duration::from_secs(120),
        data_channel: false,
        trace: false,
        ..Default::default()
    };
    let plan = Plan::Outgoing(CallSpec::Meeting(MeetingTarget {
        thread_id: "demo".into(),
        message_id: None,
        tenant_id: "tenant".into(),
        organizer_id: "organizer".into(),
        meeting_data: None,
    }));
    let (mut handle, mut control) = crate::control::call_channel();
    let mut live = Live::default();
    let mut state = CallState::Connecting;
    let mut report = CallReport::default();
    let timeline = Timeline::new(false);
    let mut phase = 0u8;
    let mut finished = false;
    let mut updates = Vec::new();
    let commands = handle.commands.clone();
    let before_tick = |s: &mut setup::DriveState, _: &CallState, _: &mut CallControl| {
        while let Ok(update) = handle.updates.try_recv() {
            updates.push(update);
        }
        if finished {
            return;
        }
        match phase {
            0 => {
                make_direct(s);
                s.remote_set = false;
                commands.send(hold.take().unwrap()).unwrap();
                // Handled after the hold, so its answer shows that the hold is through.
                commands.send(CallCommand::Mute(MuteCommand::Mute)).unwrap();
                phase = 1;
            }
            1 if updates
                .iter()
                .any(|update| matches!(update, CallUpdate::Muted(true))) =>
            {
                assert!(!s.remote_set);
                assert_eq!(s.switch_held, for_switch);
                assert_eq!(updates.contains(&CallUpdate::HeldForSwitch), for_switch);
                assert!(!updates.contains(&CallUpdate::Hold(HoldState::Active)));
                assert_eq!(s.hold_requested, Some(true));
                commands.send(CallCommand::Hold(false)).unwrap();
                phase = 2;
            }
            2 if updates.contains(&CallUpdate::Hold(HoldState::Active)) => {
                assert!(!s.remote_set);
                assert_eq!(s.hold_requested, None);
                assert!(!s.switch_held);
                finished = true;
                let _ = commands.send(CallCommand::Hangup);
            }
            _ => {}
        }
    };
    let result = timeout(
        Duration::from_secs(15),
        drive(
            &engine.inner,
            &options,
            &timeline,
            &Arc::default(),
            plan,
            &mut live,
            &mut control,
            &mut state,
            &mut report,
            before_tick,
        ),
    )
    .await;
    for peer in &live.peers {
        peer.close();
    }
    if let Some(broker) = live.broker {
        broker.abort();
    }
    assert!(matches!(result, Ok(Ok(()))) && finished, "{result:?}");
}
