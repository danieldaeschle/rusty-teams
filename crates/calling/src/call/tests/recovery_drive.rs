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
        crate::signaling::EPCONV_URL,
    );
    let mut diagnostics = engine.subscribe_recovery();
    let options = CallOptions {
        audio: AudioMode::Silence,
        video: VideoMode::Off,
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
                s.current.note_answer(Some("live".into()), &Ok(json!({})));
                s.current.note_answer(
                    Some("rejected".into()),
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
                    s.current.answer_ack = Some("late".into());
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
    let result = timeout(
        Duration::from_secs(150),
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
    } else if matches!(outcome, Outcome::MissedMute | Outcome::ParkedShareSound) {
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
    let mut sdp = String::new();
    let mut in_share = false;
    for line in offered.signaled.sdp.lines() {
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
    mut step: impl FnMut(
        &mut setup::DriveState,
        &mpsc::UnboundedSender<TrouterCallback>,
        &mpsc::UnboundedSender<CallCommand>,
        &mut Vec<CallUpdate>,
        &Arc<std::sync::Mutex<Vec<String>>>,
    ) -> bool
    + Send,
) -> (Vec<CallUpdate>, Vec<Value>) {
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
    let before_tick = |s: &mut setup::DriveState, _: &CallState| {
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
        if !s.remote_set || !s.local_video.share_sending() {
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
            let _ = commands.send(CallCommand::Hangup);
        }
    };
    let result = timeout(
        Duration::from_secs(60),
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
    let (updates, bodies) =
        run_meeting_share_scenario(true, |s, cb_tx, commands, _, requests| {
            match phase {
                0 => {
                    commands.send(CallCommand::StartShare(share_source())).unwrap();
                    phase = 1;
                }
                1 if s.local_video.share_live()
                    && !update_md_bodies(&requests.lock().unwrap()).is_empty() =>
                {
                    cb_tx
                        .send(TrouterCallback {
                            request_id: 1,
                            content_encoding: None,
                            path: format!(
                                "callAgent/{}/cs/conversation/contentSharingUpdate/",
                                s.links.call_id()
                            ),
                            body: json!({
                                "contentSharingUpdate": {
                                    "sessionId": "wb-1",
                                    "identifier": "whiteboard",
                                    "presenter": {"id": "8:orgid:ana", "displayName": "Ana"},
                                    "subject": "Whiteboard",
                                    "sessionState": {"url": "https://app.whiteboard.microsoft.com/me/whiteboards/1"}
                                }
                            })
                            .to_string(),
                        })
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
