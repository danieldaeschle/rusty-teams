//! Exercise the real drive loop and SDP stack. Only the Teams tab and transport
//! state notifications are scripted; no account, camera or microphone is used.
use super::*;
use chatsvc::{Liveness, TrouterEndpoint};
use serde_json::json;
use session::{App, BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};

const LEG: &str = "https://teams.microsoft.com/original";
const NEXT_LEG: &str = "https://teams.microsoft.com/successor";
const NEW_CONTROL: &str = "https://teams.microsoft.com/new-control";
const NOTIFY: &str = "https://teams.microsoft.com/notify";
const OFFER: &str = "https://teams.microsoft.com/offer";
const ENDPOINT_STATE: &str = "https://teams.microsoft.com/endpoint-state";
const LEAVE: &str = "https://teams.microsoft.com/leave";

#[derive(Default)]
struct MeetingTab {
    requests: Arc<std::sync::Mutex<Vec<String>>>,
    missed_mute: bool,
}

impl Transport for MeetingTab {
    fn check(&self) -> BoxFuture<'_, session::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
        let requests = self.requests.clone();
        let missed_mute = self.missed_mute;
        Box::pin(async move {
            let TabChannel {
                control,
                mut commands,
                ..
            } = TabChannel::new(false);
            tokio::spawn(async move {
                let mut snapshots = 0;
                while let Some(command) = commands.recv().await {
                    let script = command.params["expression"].as_str().unwrap_or_default();
                    let body = if script.contains("/trap/tokens") {
                        json!({"tokens":[{"username":"demo","password":"demo"}],"expires":3600})
                    } else if script.contains("/epconv") {
                        json!({
                            "conversationController":"https://teams.microsoft.com/join",
                            "links":{"notificationLinks":NOTIFY,"updateEndpointState":ENDPOINT_STATE,"leave":LEAVE},
                            "roster":{"sequenceNumber":1,"participants":{"gone":{"state":"active"}}}
                        })
                    } else if script.contains(NOTIFY) {
                        snapshots += 1;
                        if missed_mute && snapshots <= 2 {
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
                    requests.lock().unwrap().push(script.to_owned());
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

fn endpoint(route: &str) -> TrouterEndpoint {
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

async fn run_meeting(outcome: Outcome) {
    let tab = Arc::new(MeetingTab {
        missed_mute: outcome == Outcome::MissedMute,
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
    let mut diagnostics = engine.subscribe_recovery();
    let options = CallOptions {
        audio: AudioMode::Silence,
        video: if outcome == Outcome::DirectStopShare {
            VideoMode::Pattern
        } else {
            VideoMode::Off
        },
        relay_host: "127.0.0.1".into(),
        // The parallel SDP tests use the same native WebRTC thread. A slow
        // offer can time out there; leave room for drive's real retry.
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
    let before_tick = |s: &mut setup::DriveState, state: &CallState| {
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
async fn prepared_join(click: bool) -> Vec<String> {
    let tab = Arc::new(MeetingTab::default());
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
        while !requests().iter().any(|r| r.contains(ENDPOINT_STATE)) {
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
    let requests = prepared_join(true).await;
    let entered: Vec<_> = requests
        .iter()
        .filter(|r| r.contains(ENDPOINT_STATE))
        .collect();
    assert_eq!(entered.len(), 1);
    assert!(entered[0].contains("\"preheatProperties\":0"));
    assert!(entered[0].contains("\"isMuted\":true"));
}

#[tokio::test]
async fn a_cancelled_preview_leaves_without_ever_entering() {
    let requests = prepared_join(false).await;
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
