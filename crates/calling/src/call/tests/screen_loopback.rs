//! Real libwebrtc peers and receive pipeline; only Teams signaling and the
//! mixer roster are simulated. No account, display capture or relay required.
//! Run manually with `cargo t screen_loopback -- --ignored`.
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::video_frame::I420Buffer;
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_source::native::NativeVideoSource;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::{interval, timeout};

use super::peer_sdp::{AnswerVideo, AnsweredMedia, answer_offer_with};
use crate::roster::Roster;
use crate::sdp::{self, Attribute, OfferPlan};
use crate::video_frame::{VideoHub, VideoKey};
use crate::video_layout::{SlotTable, VideoRouter};
use crate::video_receive::{VideoCounters, VideoReceive, spawn_video_pump};
use crate::video_send::LocalSink;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;

// Keep the sender's real ICE, fingerprint, payloads and primary SSRC. Once
// escalated, advertise the SSRC only via the mixer's multi-stream range.
fn screen_offer(browser: &str, plan: &OfferPlan, mixer: bool) -> String {
    let offer = sdp::to_teams_offer(browser, plan, &mut || 1000).unwrap();
    let mut teams = sdp::parse(&offer.sdp).unwrap();
    let screen = &mut teams.media[0];
    assert_eq!(screen.value("label"), Some("applicationsharing-video"));
    let range = if mixer {
        let primary = screen
            .value("ssrc")
            .unwrap()
            .split_once(' ')
            .unwrap()
            .0
            .to_owned();
        screen.attributes.retain(|a| {
            !matches!(
                a.name.as_str(),
                "ssrc" | "ssrc-group" | "x-ssrc-range" | "msid"
            )
        });
        screen
            .attributes
            .push(Attribute::with_value("x-source-streamid", "72"));
        format!("2 {primary} 1 0")
    } else {
        "2 1 1 1".into()
    };
    screen
        .attributes
        .push(Attribute::with_value("x-multi-stream", range));
    sdp::write(&teams)
}

fn roster(presenter: &str, source: u32) -> Roster {
    let mut roster = Roster::default();
    roster.apply(&json!({
        "type": "Delta", "sequenceNumber": 1,
        "participants": {(presenter): {
            "version": 1, "state": "active",
            "endpoints": {"ep": {"call": {"mediaStreams": [{
                "type": "applicationsharing-video", "direction": "sendonly", "sourceId": source
            }]}}}
        }}
    }));
    roster
}

struct Pictures {
    sink: LocalSink,
    hub: Arc<VideoHub>,
    counters: Arc<VideoCounters>,
}

impl Pictures {
    // Each phase has a distinct brightness so a queued frame from the last
    // phase cannot satisfy the next one. Allow for lossy YUV conversion.
    async fn send_until(&mut self, phase: &str, luma: u8, held: bool) {
        let received = self.counters.received.load(Ordering::Relaxed);
        let mut tick = interval(Duration::from_millis(80));
        self.hub.drain();
        timeout(Duration::from_secs(15), async {
            loop {
                tick.tick().await;
                let mut frame = I420Buffer::new(WIDTH, HEIGHT);
                let (y, u, v) = frame.data_mut();
                y.fill(luma);
                u.fill(128);
                v.fill(128);
                self.sink.push(frame);
                for (key, picture) in self.hub.drain() {
                    assert!(!held, "published a screen while held");
                    assert_eq!(key, VideoKey::Screen);
                    assert_eq!(
                        picture.bgra.len(),
                        (picture.width * picture.height * 4) as usize
                    );
                    assert!(!picture.bgra.is_empty());
                    let expected = ((u16::from(luma) - 16) * 255 / 219) as u8;
                    if picture
                        .bgra
                        .chunks_exact(4)
                        .all(|p| p[..3].iter().all(|c| c.abs_diff(expected) < 12))
                    {
                        return;
                    }
                }
                // Prove the decoder is still receiving while publication is blocked.
                if held && self.counters.received.load(Ordering::Relaxed) >= received + 4 {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{phase}: decoded {}, published {}",
                self.counters.received.load(Ordering::Relaxed),
                self.counters.published.load(Ordering::Relaxed)
            )
        });
    }
}

async fn negotiate(
    sender: &PeerConnection,
    receiver: &PeerConnection,
    previous: Option<&OfferPlan>,
    held: bool,
) -> AnsweredMedia {
    let offer = sender.create_offer(OfferOptions::default()).await.unwrap();
    let browser = offer.to_string();
    sender.set_local_description(offer).await.unwrap();
    let mid = sender.transceivers()[0].mid().unwrap();
    let plan = OfferPlan {
        screen_share_mids: vec![mid.clone()],
        ..Default::default()
    };
    let mixer = previous.is_some();
    let teams = screen_offer(&browser, &plan, mixer);
    let answered = answer_offer_with(
        receiver,
        None,
        &teams,
        previous,
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        true,
        mixer,
        held,
    )
    .await
    .unwrap();
    assert_eq!(answered.remote.plan().screen_share_mids, [mid.clone()]);
    assert_eq!(answered.receiving_share_mid.as_ref(), Some(&mid));
    assert_eq!(answered.answer_sdp.contains("a=inactive"), held);
    if mixer {
        // A bundled connection can demux on MID alone. Also verify the range
        // was mapped to the actual sender SSRC, even if decoding would succeed.
        let remote = sdp::parse(&answered.remote.browser_sdp).unwrap();
        let primary = |media: &sdp::Media| {
            media
                .value("ssrc")
                .unwrap()
                .split_once(' ')
                .unwrap()
                .0
                .parse::<u32>()
                .unwrap()
        };
        assert_eq!(
            primary(&remote.media[0]),
            primary(&sdp::parse(&browser).unwrap().media[0])
        );
    }
    // The synthetic sender speaks WebRTC. Feed it the local answer so it
    // keeps sending during Hold, even though Teams sees an inactive line.
    sender
        .set_remote_description(receiver.current_local_description().unwrap())
        .await
        .unwrap();
    answered
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "manual H.264 and ICE loopback; run cargo t screen_loopback -- --ignored"]
async fn screen_loopback_survives_mixer_reoffer_hold_resume_and_new_presenter() {
    let factory = crate::devices::shared_factory();
    let sender = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let receiver = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let (to_receiver, mut incoming) = mpsc::unbounded_channel();
    let (to_sender, mut outgoing) = mpsc::unbounded_channel();
    sender.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_receiver.send(c);
    })));
    receiver.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_sender.send(c);
    })));
    let (tracks, mut received_tracks) = mpsc::unbounded_channel();
    receiver.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = tracks.send((event.transceiver.mid(), track));
        }
    })));
    let source = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        true,
    );
    let line = sender
        .add_transceiver(
            MediaStreamTrack::Video(factory.create_video_track("screen", source.clone())),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["screen".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();
    // A single primary SSRC avoids inventing a mixer RTX offset.
    let codecs: Vec<_> = factory
        .get_rtp_sender_capabilities(MediaType::Video)
        .codecs
        .into_iter()
        .filter(|c| c.mime_type.eq_ignore_ascii_case("video/H264"))
        .collect();
    assert!(!codecs.is_empty());
    line.set_codec_preferences(codecs).unwrap();
    let (updates, _ready) = mpsc::unbounded_channel();
    let mut pictures = Pictures {
        sink: LocalSink::new(source, None),
        hub: VideoHub::new(updates),
        counters: Arc::default(),
    };
    let mut video = VideoReceive::new("8:orgid:local".into(), VideoRouter::default());
    let direct = negotiate(&sender, &receiver, None, false).await;
    let mut plan = direct.remote.plan();
    let mid = direct.receiving_share_mid.unwrap();
    let tx = sender.clone();
    let rx = receiver.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = incoming.recv() => { let _ = rx.add_ice_candidate(c).await; }
                Some(c) = outgoing.recv() => { let _ = tx.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });
    let (track_mid, track) = timeout(Duration::from_secs(5), received_tracks.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(track_mid.as_ref(), Some(&mid));
    video.router().set(&mid, Some(VideoKey::Screen));
    let pump = spawn_video_pump(
        track,
        mid.clone(),
        video.router().clone(),
        pictures.hub.clone(),
        pictures.counters.clone(),
    );
    pictures.send_until("direct", 50, false).await;

    // From here on only roster selection can route a frame to the stage.
    video.router().set(&mid, None);
    let first = roster("8:orgid:first", 207);
    for (phase, held, luma) in [
        ("mixer", false, 100),
        ("hold", true, 130),
        ("resume", false, 165),
    ] {
        video.set_meeting_held(held);
        video.reselect(&first);
        let answered = negotiate(&sender, &receiver, Some(&plan), held).await;
        plan = answered.remote.plan();
        let streams = sdp::stream_lines(&answered.offer_sdp, &answered.remote.lines).unwrap();
        let slots = SlotTable::from_streams(&streams);
        assert_eq!(slots.screen.as_ref().unwrap().stream_id, 72);
        video.negotiated(slots, None);
        video.reselect(&first);
        assert_eq!(
            video.router().key_for(&mid),
            (!held).then_some(VideoKey::Screen)
        );
        pictures.send_until(phase, luma, held).await;
    }
    assert_eq!(video.reselect(&Roster::default()).screen_sharer, Some(None));
    assert_eq!(video.router().key_for(&mid), None);
    let next = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        true,
    );
    let track = factory.create_video_track("next-screen", next.clone());
    line.sender()
        .set_track(Some(MediaStreamTrack::Video(track)))
        .unwrap();
    pictures.sink = LocalSink::new(next, None);
    assert_eq!(
        video.reselect(&roster("8:orgid:second", 308)).screen_sharer,
        Some(Some("8:orgid:second".into()))
    );
    pictures.send_until("next presenter", 215, false).await;
    for task in [relay, pump] {
        task.abort();
        let _ = task.await;
    }
    sender.close();
    receiver.close();
}

/// A replacement peer that is answered during our hold must not start with the screen on.
#[tokio::test]
async fn an_answer_with_our_share_is_paused_during_our_hold() {
    let factory = crate::devices::shared_factory();
    for held in [true, false] {
        let mixer = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let ours = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let track = |label: &str| {
            let (width, height) = (WIDTH, HEIGHT);
            let source = NativeVideoSource::new(VideoResolution { width, height }, true);
            factory.create_video_track(label, source)
        };
        mixer
            .add_transceiver(
                MediaStreamTrack::Video(track("theirs")),
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["theirs".into()],
                    send_encodings: vec![],
                },
            )
            .unwrap();
        let offer = mixer.create_offer(OfferOptions::default()).await.unwrap();
        let browser = offer.to_string();
        mixer.set_local_description(offer).await.unwrap();
        let mid = mixer.transceivers()[0].mid().unwrap();
        let plan = OfferPlan {
            screen_share_mids: vec![mid.clone()],
            ..Default::default()
        };
        answer_offer_with(
            &ours,
            None,
            &screen_offer(&browser, &plan, false),
            None,
            AnswerVideo::Receive,
            Some(mid.clone()),
            Some(&track("ours")),
            false,
            None,
            true,
            true,
            held,
        )
        .await
        .unwrap();
        let share = super::peer_sdp::peer_transceiver(&ours, &mid).unwrap();
        assert!(share.sender().track().is_some());
        let encodings = share.sender().parameters().encodings;
        assert!(!encodings.is_empty());
        assert!(encodings.iter().all(|encoding| encoding.active != held));
        mixer.close();
        ours.close();
    }
}

/// What the peer hears of the computer sound: muting the microphone leaves it on, only the track
/// itself silences it, and it comes back without a negotiation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real two-peer audio loopback; run with --ignored"]
async fn computer_sound_reaches_the_peer_unless_its_track_is_off() {
    use crate::audio::{SAMPLE_RATE, rms};
    use crate::audio_io::AudioMode;
    use crate::devices::DeviceChoice;
    use crate::mic_processing::MicSettings;
    use crate::software_audio::{SoftwareAudio, SoftwareAudioPlan};
    use futures_util::StreamExt;
    use libwebrtc::audio_stream::native::NativeAudioStream;

    /// Loudness of 1 s, after the 1 s in which earlier sound may still arrive.
    async fn heard(stream: &mut NativeAudioStream) -> f32 {
        let started = tokio::time::Instant::now();
        let mut samples = Vec::new();
        while started.elapsed() < Duration::from_secs(2) {
            if let Ok(Some(frame)) = timeout(Duration::from_millis(100), stream.next()).await
                && started.elapsed() > Duration::from_secs(1)
            {
                samples.extend_from_slice(&frame.data);
            }
        }
        rms(&samples)
    }

    let factory = crate::devices::shared_factory();
    let ours = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let theirs = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let (to_theirs, mut for_theirs) = mpsc::unbounded_channel();
    let (to_ours, mut for_ours) = mpsc::unbounded_channel();
    ours.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_theirs.send(c);
    })));
    theirs.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_ours.send(c);
    })));
    let (tracks, mut received) = mpsc::unbounded_channel();
    theirs.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Audio(track) = event.track {
            let _ = tracks.send(track);
        }
    })));
    let plan = SoftwareAudioPlan::wanted(MicSettings::default(), true, false).unwrap();
    let sound = SoftwareAudio::start(
        &factory,
        AudioMode::Silence,
        0.,
        &DeviceChoice::SystemDefault,
        plan,
        false,
        None,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
    )
    .unwrap();
    ours.add_track(MediaStreamTrack::Audio(sound.track.clone()), &["mic"])
        .unwrap();
    let offer = ours.create_offer(OfferOptions::default()).await.unwrap();
    ours.set_local_description(offer.clone()).await.unwrap();
    theirs.set_remote_description(offer).await.unwrap();
    let answer = theirs
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    theirs.set_local_description(answer.clone()).await.unwrap();
    ours.set_remote_description(answer).await.unwrap();
    let (a, b) = (ours.clone(), theirs.clone());
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_theirs.recv() => { let _ = b.add_ice_candidate(c).await; }
                Some(c) = for_ours.recv() => { let _ = a.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });
    let track = timeout(Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();
    let mut stream = NativeAudioStream::new(track, SAMPLE_RATE as i32, 1);
    let normal = heard(&mut stream).await;
    super::audio_switch::silence_for_hold(true, false, None, Some(&sound));
    let microphone_muted = heard(&mut stream).await;
    sound.track.set_enabled(false);
    let track_off = heard(&mut stream).await;
    sound.track.set_enabled(true);
    let back = heard(&mut stream).await;
    println!(
        "heard: normal {normal}, microphone muted {microphone_muted}, track off {track_off}, on again {back}"
    );
    relay.abort();
    ours.close();
    theirs.close();
    assert!(normal > 0. && back > normal / 2.);
    assert!(microphone_muted > normal / 2., "a mute keeps the sound");
    assert!(track_off < normal / 100.);
}

/// Frames sent on the line `mid` so far, from the sender's own statistics.
async fn share_frames_sent(peer: &PeerConnection, mid: &str) -> u32 {
    use libwebrtc::stats::RtcStats;
    peer.get_stats()
        .await
        .unwrap()
        .into_iter()
        .filter_map(|entry| match entry {
            RtcStats::OutboundRtp(outbound) if outbound.outbound.mid == mid => {
                Some(outbound.outbound.frames_sent)
            }
            _ => None,
        })
        .sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real two-peer media loopback; run with --ignored"]
async fn one_to_one_share_takeover_back_delivers_real_frames() {
    use super::escalation::stop_direct_share_after_offer;
    use super::peer_sdp::{
        Change, apply_answer, apply_hold_answer, build_same_peer_offer, remember_share_mid,
    };
    use super::share_end::ShareEnd;
    use super::share_takeover::ShareStolenReason;
    use crate::call::Layout;
    use crate::hold::direction_of;
    use crate::screen::{ShareKind, ShareSource};
    use crate::video_layout::{CAMERA_MID, VideoLines};
    use crate::video_send::{LocalVideo, VideoMode};
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::stats::RtcStats;

    fn prefer_constrained_baseline_h264(sdp_text: &str) -> String {
        let mut parsed = sdp::parse(sdp_text).unwrap();
        for media in &mut parsed.media {
            if media.kind != "video" {
                continue;
            }
            let cb_payloads: Vec<String> = media
                .values("fmtp")
                .filter(|v| {
                    v.contains("profile-level-id=42e0") && v.contains("packetization-mode=1")
                })
                .filter_map(|v| v.split(' ').next().map(str::to_owned))
                .collect();
            if cb_payloads.is_empty() {
                continue;
            }
            let rtx_payloads: Vec<String> = media
                .values("fmtp")
                .filter(|v| {
                    cb_payloads
                        .iter()
                        .any(|pt| v.contains(&format!("apt={pt}")))
                })
                .filter_map(|v| v.split(' ').next().map(str::to_owned))
                .collect();
            let keep: Vec<String> = cb_payloads.into_iter().chain(rtx_payloads).collect();
            media.formats.retain(|f| keep.contains(f));
            media.attributes.retain(|attr| {
                if matches!(attr.name.as_str(), "rtpmap" | "fmtp" | "rtcp-fb")
                    && let Some(val) = attr.value.as_deref()
                    && let Some(pt) = val.split(' ').next()
                    && pt != "*"
                {
                    return keep.contains(&pt.to_owned());
                }
                true
            });
        }
        sdp::write(&parsed)
    }

    let factory = crate::devices::shared_factory();
    let local_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let remote_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();

    let (to_remote, mut for_remote) = mpsc::unbounded_channel();
    let (to_local, mut for_local) = mpsc::unbounded_channel();
    local_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_remote.send(c);
    })));
    remote_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_local.send(c);
    })));

    let (remote_tracks_tx, mut remote_tracks_rx) = mpsc::unbounded_channel();
    remote_pc.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = remote_tracks_tx.send((event.transceiver.mid(), track));
        }
    })));
    let (local_tracks_tx, mut local_tracks_rx) = mpsc::unbounded_channel();
    local_pc.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = local_tracks_tx.send((event.transceiver.mid(), track));
        }
    })));

    // Establish initial 1:1 call shaped like an offer from Teams (`audio_0`, `video_1 recvonly`)
    // so local's added share line gets `mid = "0"`.
    let remote_mic = factory.create_audio_track(
        "remote-mic",
        NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
    );
    remote_pc
        .add_transceiver(
            MediaStreamTrack::Audio(remote_mic),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendRecv,
                stream_ids: vec!["remote-mic".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();
    remote_pc
        .add_transceiver_for_media(
            MediaType::Video,
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::RecvOnly,
                stream_ids: vec![],
                send_encodings: vec![],
            },
        )
        .unwrap();

    let init_offer = remote_pc
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    let init_offer_sdp = init_offer
        .to_string()
        .replace("a=group:BUNDLE 0 1", "a=group:BUNDLE audio_0 video_1")
        .replace("a=mid:0\r\n", "a=mid:audio_0\r\n")
        .replace("a=mid:1\r\n", "a=mid:video_1\r\n");
    remote_pc
        .set_local_description(SessionDescription::parse(&init_offer_sdp, SdpType::Offer).unwrap())
        .await
        .unwrap();
    let init_teams = sdp::to_teams_offer(&init_offer_sdp, &OfferPlan::default(), &mut || 1000)
        .unwrap()
        .sdp;

    let local_mic = factory.create_audio_track(
        "local-mic",
        NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
    );
    let answered = answer_offer_with(
        &local_pc,
        Some(&local_mic),
        &init_teams,
        None,
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    let mut plan = answered.remote.plan();
    let camera_mid = answered.camera_mid.unwrap_or_else(|| CAMERA_MID.into());
    remote_pc
        .set_remote_description(local_pc.current_local_description().unwrap())
        .await
        .unwrap();

    let l_relay = local_pc.clone();
    let r_relay = remote_pc.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_remote.recv() => { let _ = r_relay.add_ice_candidate(c).await; }
                Some(c) = for_local.recv() => { let _ = l_relay.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });

    let (updates, _updates_rx) = mpsc::unbounded_channel();
    let local_hub = VideoHub::new(updates.clone());
    let mut local_video = LocalVideo::new(&factory, VideoMode::Pattern, local_hub.clone(), updates);
    let camera_line = local_pc
        .transceivers()
        .into_iter()
        .find(|t| t.mid().as_deref() == Some(camera_mid.as_str()))
        .unwrap();
    local_video
        .set_lines(VideoLines {
            camera: camera_line,
            share: None,
        })
        .unwrap();

    // Helper: remote answers local's Teams offer via browser SDP round-trip.
    let screen_source = ShareSource {
        id: 1,
        kind: ShareKind::Screen,
        title: "Test screen".into(),
        camera: None,
    };

    // Phase 1: Local starts sharing screen on a new 1:1 share line.
    super::escalation::attach_share_line(
        &local_pc,
        &factory,
        &mut local_video,
        &plan,
        Some(&camera_mid),
    )
    .unwrap();
    local_video.start_share(&screen_source).unwrap();
    let (browser_offer_1, signaled_1) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    local_video.apply_pending_share_parameters().unwrap();
    let share_mid = local_video
        .share_mid()
        .expect("share mid after first offer");
    remember_share_mid(&mut plan, &share_mid);

    let remote_offer_1 = sdp::from_teams_offer(&signaled_1.sdp).unwrap();
    let remote_offer_1_sdp = prefer_constrained_baseline_h264(&remote_offer_1.browser_sdp);
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_offer_1_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_ans_1 = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_ans_1_sdp = remote_ans_1.to_string();
    remote_pc.set_local_description(remote_ans_1).await.unwrap();
    let teams_ans_1 = sdp::to_teams_answer(&remote_ans_1_sdp, &remote_offer_1, &mut || 2000)
        .unwrap()
        .sdp;
    apply_answer(&local_pc, &teams_ans_1, &signaled_1, &browser_offer_1)
        .await
        .unwrap();

    // Verify remote receives real decoded frames in Phase 1.
    let mut remote_share_track = None;
    timeout(Duration::from_secs(10), async {
        while let Some((mid, track)) = remote_tracks_rx.recv().await {
            if mid.as_deref() == Some(share_mid.as_str()) {
                remote_share_track = Some(track);
                break;
            }
        }
    })
    .await
    .expect("remote receives share track in Phase 1");
    let remote_share_track = remote_share_track.unwrap();
    let (r_updates, _r_rx) = mpsc::unbounded_channel();
    let remote_hub = VideoHub::new(r_updates);
    let remote_router = VideoRouter::default();
    remote_router.set(&share_mid, Some(VideoKey::Screen));
    let remote_counters = Arc::new(VideoCounters::default());
    let remote_pump = spawn_video_pump(
        remote_share_track,
        share_mid.clone(),
        remote_router,
        remote_hub.clone(),
        remote_counters.clone(),
    );

    timeout(Duration::from_secs(15), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < 3 {
            tick.tick().await;
        }
    })
    .await
    .expect("Phase 1: remote must decode local screen frames");

    let answer_for_remote = |ans: &super::peer_sdp::AnsweredMedia| {
        let audio_dir = direction_of(&ans.answer_sdp, "audio_0");
        let browser = local_pc.current_local_description().unwrap().to_string();
        let synced = match audio_dir.as_deref() {
            Some("inactive") => crate::hold::rewrite_directions(&browser, |line| {
                (line.mid == "audio_0").then_some("inactive")
            }),
            Some("recvonly") => crate::hold::rewrite_directions(&browser, |line| {
                (line.mid == "audio_0").then_some("recvonly")
            }),
            _ => browser,
        };
        SessionDescription::parse(&synced, SdpType::Answer).unwrap()
    };

    // Phase 1b: Teams sends a follow-up `recvonly` re-offer on the SAME share_mid!
    let remote_share_transceiver = remote_pc
        .transceivers()
        .into_iter()
        .find(|t| t.mid().as_deref() == Some(share_mid.as_str()))
        .unwrap();
    remote_share_transceiver
        .set_direction(RtpTransceiverDirection::RecvOnly)
        .unwrap();
    let followup_1 = remote_pc
        .create_offer(OfferOptions {
            offer_to_receive_audio: false,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .unwrap();
    let followup_1_sdp = followup_1.to_string();
    assert_eq!(
        direction_of(&followup_1_sdp, &share_mid).as_deref(),
        Some("recvonly")
    );
    remote_pc.set_local_description(followup_1).await.unwrap();
    let followup_1_teams = sdp::to_teams_offer(&followup_1_sdp, &plan, &mut || 2500)
        .unwrap()
        .sdp;
    let share_track_1b = local_video.share_track();
    let ans_1b = answer_offer_with(
        &local_pc,
        None,
        &followup_1_teams,
        Some(&plan),
        AnswerVideo::Receive,
        local_video
            .share_live()
            .then(|| local_video.share_mid())
            .flatten(),
        local_video.share_live().then_some(&share_track_1b),
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(ans_1b.receiving_share_mid, None);
    remote_pc
        .set_remote_description(answer_for_remote(&ans_1b))
        .await
        .unwrap();
    let phase1b_before = remote_counters.received.load(Ordering::Relaxed);
    timeout(Duration::from_secs(10), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < phase1b_before + 3 {
            tick.tick().await;
        }
    })
    .await
    .expect("Phase 1b: remote keeps decoding after follow-up recvonly re-offer");

    // Phase 1b-hold: we hold, with the real hold offer and answer. The remote keeps its receiving
    // line open, so every frame that still leaves us is counted.
    local_video.set_share_paused(true).unwrap();
    let (held_offer, held_signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        true,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        sdp::parse(&held_signaled.sdp)
            .unwrap()
            .media
            .iter()
            .filter(|media| media.kind == "video" && media.port != "0")
            .filter(|media| media.direction() != Some("inactive"))
            .count(),
        0,
        "Teams is told that every video line is on hold"
    );
    let heard_offer = sdp::from_teams_offer(&held_signaled.sdp).unwrap();
    let still_listening = crate::hold::rewrite_directions(&heard_offer.browser_sdp, |line| {
        match direction_of(&held_offer, line.mid).as_deref() {
            Some("sendrecv") => Some("sendrecv"),
            Some("sendonly") => Some("sendonly"),
            Some("recvonly") => Some("recvonly"),
            _ => None,
        }
    });
    remote_pc
        .set_remote_description(
            SessionDescription::parse(
                &prefer_constrained_baseline_h264(&still_listening),
                SdpType::Offer,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let held_answer = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let held_answer_sdp = held_answer.to_string();
    assert_eq!(
        direction_of(&held_answer_sdp, &share_mid).as_deref(),
        Some("recvonly"),
        "the peer still listens"
    );
    remote_pc.set_local_description(held_answer).await.unwrap();
    let mut held_ssrc = 2600;
    let held_answer = sdp::to_teams_answer(&held_answer_sdp, &heard_offer, &mut || {
        held_ssrc += 1;
        held_ssrc
    })
    .unwrap()
    .sdp;
    let mut held_camera_mid = None;
    apply_hold_answer(
        &local_pc,
        &crate::hold::all_inactive(&held_answer),
        &held_signaled,
        &held_offer,
        &Change::hold(),
        Some(&camera_mid),
        &mut held_camera_mid,
    )
    .await
    .unwrap();
    // Frames that were on their way when the hold began do not count.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (decoded, sent) = (
        remote_counters.received.load(Ordering::Relaxed),
        share_frames_sent(&local_pc, &share_mid).await,
    );
    assert!(sent > 0, "the statistics know the share line");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let held_decoded = remote_counters.received.load(Ordering::Relaxed) - decoded;
    let held_sent = share_frames_sent(&local_pc, &share_mid).await - sent;
    assert_eq!(
        (held_decoded, held_sent),
        (0, 0),
        "screen frames (decoded by the peer, sent by us) in 2 s of our own hold"
    );

    // Resume without an offer from the remote in between: the same share goes on.
    let (resumed_offer, resumed_signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    let heard_resume = sdp::from_teams_offer(&resumed_signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(
                &prefer_constrained_baseline_h264(&heard_resume.browser_sdp),
                SdpType::Offer,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let resumed_answer = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let resumed_answer_sdp = resumed_answer.to_string();
    remote_pc
        .set_local_description(resumed_answer)
        .await
        .unwrap();
    let resumed_answer = sdp::to_teams_answer(&resumed_answer_sdp, &heard_resume, &mut || {
        held_ssrc += 1;
        held_ssrc
    })
    .unwrap()
    .sdp;
    apply_hold_answer(
        &local_pc,
        &resumed_answer,
        &resumed_signaled,
        &resumed_offer,
        &Change::Resume,
        Some(&camera_mid),
        &mut held_camera_mid,
    )
    .await
    .unwrap();
    let before_resume = remote_counters.received.load(Ordering::Relaxed);
    assert_eq!(before_resume, decoded, "nothing before the hold has ended");
    local_video.set_share_paused(false).unwrap();
    timeout(Duration::from_secs(10), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < before_resume + 3 {
            tick.tick().await;
        }
    })
    .await
    .expect("the share continues after our hold");

    // Phase 1c: during our hold the remote mirrors it with `inactive`. Resume offers the share
    // again, and its frames must arrive again.
    local_video.set_share_paused(true).unwrap();
    remote_share_transceiver
        .set_direction(RtpTransceiverDirection::Inactive)
        .unwrap();
    let mirrored = remote_pc
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    let mirrored_sdp = mirrored.to_string();
    assert_eq!(
        direction_of(&mirrored_sdp, &share_mid).as_deref(),
        Some("inactive")
    );
    remote_pc.set_local_description(mirrored).await.unwrap();
    let mut ssrc = 2700;
    let mirrored_teams = sdp::to_teams_offer(&mirrored_sdp, &plan, &mut || {
        ssrc += 1;
        ssrc
    })
    .unwrap()
    .sdp;
    let share_track_1c = local_video.share_track();
    let mirrored_ans = answer_offer_with(
        &local_pc,
        None,
        &mirrored_teams,
        Some(&plan),
        AnswerVideo::Receive,
        local_video.share_mid(),
        Some(&share_track_1c),
        false,
        None,
        false,
        false,
        true,
    )
    .await
    .unwrap();
    remote_pc
        .set_remote_description(answer_for_remote(&mirrored_ans))
        .await
        .unwrap();
    assert!(!local_video.share_sending());
    remote_share_transceiver
        .set_direction(RtpTransceiverDirection::RecvOnly)
        .unwrap();
    let (browser_offer_1c, signaled_1c) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    let remote_offer_1c = sdp::from_teams_offer(&signaled_1c.sdp).unwrap();
    let remote_offer_1c_sdp = prefer_constrained_baseline_h264(&remote_offer_1c.browser_sdp);
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_offer_1c_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_ans_1c = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_ans_1c_sdp = remote_ans_1c.to_string();
    remote_pc
        .set_local_description(remote_ans_1c)
        .await
        .unwrap();
    let teams_ans_1c = sdp::to_teams_answer(&remote_ans_1c_sdp, &remote_offer_1c, &mut || 2800)
        .unwrap()
        .sdp;
    apply_answer(&local_pc, &teams_ans_1c, &signaled_1c, &browser_offer_1c)
        .await
        .unwrap();
    assert!(local_video.share_sending());
    local_video.set_share_paused(false).unwrap();
    let phase1c_before = remote_counters.received.load(Ordering::Relaxed);
    timeout(Duration::from_secs(10), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < phase1c_before + 3 {
            tick.tick().await;
        }
    })
    .await
    .expect("Phase 1c: the share continues after our hold");

    // Phase 2: Remote takes over presentation on the SAME share_mid (`a=sendonly`).
    let remote_share_source = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        true,
    );
    let remote_share_local_track =
        factory.create_video_track("remote-screen", remote_share_source.clone());
    let remote_share_transceiver = remote_pc
        .transceivers()
        .into_iter()
        .find(|t| t.mid().as_deref() == Some(share_mid.as_str()))
        .unwrap();
    remote_share_transceiver
        .sender()
        .set_track(Some(MediaStreamTrack::Video(remote_share_local_track)))
        .unwrap();
    remote_share_transceiver
        .set_direction(RtpTransceiverDirection::SendOnly)
        .unwrap();

    let takeover_offer = remote_pc
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    let takeover_offer_sdp = takeover_offer.to_string();
    assert_eq!(
        direction_of(&takeover_offer_sdp, &share_mid).as_deref(),
        Some("sendonly")
    );
    remote_pc
        .set_local_description(takeover_offer)
        .await
        .unwrap();
    let takeover_teams = sdp::to_teams_offer(&takeover_offer_sdp, &plan, &mut || 3000)
        .unwrap()
        .sdp;

    let was_sending = local_video.share_sending();
    assert!(was_sending);
    let share_track = local_video.share_track();
    let takeover_answered = answer_offer_with(
        &local_pc,
        None,
        &takeover_teams,
        Some(&plan),
        AnswerVideo::Receive,
        local_video
            .share_live()
            .then(|| local_video.share_mid())
            .flatten(),
        local_video.share_live().then_some(&share_track),
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        takeover_answered.receiving_share_mid.as_deref(),
        Some(share_mid.as_str())
    );
    assert_eq!(
        stop_direct_share_after_offer(
            &mut local_video,
            was_sending,
            takeover_answered.receiving_share_mid.is_some(),
            false,
        ),
        Some(ShareEnd::Takeover(ShareStolenReason::RemotePresenter))
    );
    assert!(!local_video.share_live());
    remote_pc
        .set_remote_description(answer_for_remote(&takeover_answered))
        .await
        .unwrap();

    // Feed a few frames from remote so Phase 2 is genuinely live.
    let mut remote_sink = LocalSink::new(remote_share_source, None);
    let local_rx_counters = Arc::new(VideoCounters::default());
    let local_rx_router = VideoRouter::default();
    local_rx_router.set(&share_mid, Some(VideoKey::Screen));
    let local_rx_track = timeout(Duration::from_secs(5), async {
        loop {
            let (mid, track) = local_tracks_rx.recv().await.expect("the peer is open");
            if mid.as_deref() == Some(share_mid.as_str()) {
                return track;
            }
        }
    })
    .await
    .expect("Phase 2: no track for the remote share");
    let local_pump = spawn_video_pump(
        local_rx_track,
        share_mid.clone(),
        local_rx_router,
        local_hub.clone(),
        local_rx_counters.clone(),
    );
    for _ in 0..200 {
        if local_rx_counters.received.load(Ordering::Relaxed) >= 3 {
            break;
        }
        let mut frame = I420Buffer::new(WIDTH, HEIGHT);
        let (y, u, v) = frame.data_mut();
        y.fill(180);
        u.fill(128);
        v.fill(128);
        remote_sink.push(frame);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let shown = local_rx_counters.received.load(Ordering::Relaxed);
    assert!(
        shown >= 3,
        "Phase 2: only {shown} frames of the remote share arrived"
    );

    // Phase 3: Local clicks Share to take presentation back on the reused share_mid!
    local_video.start_share(&screen_source).unwrap();

    let (browser_offer_3, signaled_3) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    local_video.apply_pending_share_parameters().unwrap();

    // Remote stops sending and answers recvonly (like Teams desktop when local takes over).
    remote_share_transceiver
        .set_direction(RtpTransceiverDirection::RecvOnly)
        .unwrap();
    let _ = remote_share_transceiver.sender().set_track(None);
    let remote_offer_3 = sdp::from_teams_offer(&signaled_3.sdp).unwrap();
    let remote_offer_3_sdp = prefer_constrained_baseline_h264(&remote_offer_3.browser_sdp);
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_offer_3_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_ans_3 = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_ans_3_sdp = remote_ans_3.to_string();
    remote_pc.set_local_description(remote_ans_3).await.unwrap();
    let teams_ans_3 = sdp::to_teams_answer(&remote_ans_3_sdp, &remote_offer_3, &mut || 4000)
        .unwrap()
        .sdp;
    apply_answer(&local_pc, &teams_ans_3, &signaled_3, &browser_offer_3)
        .await
        .unwrap();

    // Phase 3b: Teams sends a follow-up `recvonly` re-offer right after Phase 3!
    let followup_3 = remote_pc
        .create_offer(OfferOptions {
            offer_to_receive_audio: false,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .unwrap();
    let followup_3_sdp = followup_3.to_string();
    assert_eq!(
        direction_of(&followup_3_sdp, &share_mid).as_deref(),
        Some("recvonly")
    );
    remote_pc.set_local_description(followup_3).await.unwrap();
    let followup_3_teams = sdp::to_teams_offer(&followup_3_sdp, &plan, &mut || 4500)
        .unwrap()
        .sdp;
    let share_track_3b = local_video.share_track();
    let ans_3b = answer_offer_with(
        &local_pc,
        None,
        &followup_3_teams,
        Some(&plan),
        AnswerVideo::Receive,
        local_video
            .share_live()
            .then(|| local_video.share_mid())
            .flatten(),
        local_video.share_live().then_some(&share_track_3b),
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(ans_3b.receiving_share_mid, None);
    remote_pc
        .set_remote_description(answer_for_remote(&ans_3b))
        .await
        .unwrap();

    let baseline = remote_counters.received.load(Ordering::Relaxed);
    let delivered = timeout(Duration::from_secs(10), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < baseline + 5 {
            tick.tick().await;
        }
    })
    .await;

    let mut local_frames_encoded = 0u32;
    let mut local_packets_sent = 0u64;
    for entry in local_pc.get_stats().await.unwrap() {
        if let RtcStats::OutboundRtp(outbound) = entry
            && outbound.stream.kind == "video"
        {
            local_frames_encoded = local_frames_encoded.max(outbound.outbound.frames_encoded);
            local_packets_sent = local_packets_sent.max(outbound.sent.packets_sent);
        }
    }
    let after_received = remote_counters.received.load(Ordering::Relaxed);

    remote_pump.abort();
    local_pump.abort();
    relay.abort();
    local_video.stop_all();
    local_pc.close();
    remote_pc.close();

    assert!(
        delivered.is_ok(),
        "Phase 3: remote failed to decode frames after local took presentation back! baseline={baseline}, after={after_received}, local_frames_encoded={local_frames_encoded}, local_packets_sent={local_packets_sent}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real two-peer media loopback; run with --ignored"]
async fn one_to_one_takeover_on_remote_created_share_line_delivers_frames() {
    use super::escalation::attach_share_line;
    use super::peer_sdp::{apply_answer, build_same_peer_offer, remember_share_mids};
    use crate::call::Layout;
    use crate::screen::{ShareKind, ShareSource};
    use crate::video_layout::{CAMERA_MID, VideoLines};
    use crate::video_send::{LocalVideo, VideoMode};
    use libwebrtc::audio_source::native::NativeAudioSource;

    let factory = crate::devices::shared_factory();
    let local_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let remote_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();

    let (to_remote, mut for_remote) = mpsc::unbounded_channel();
    let (to_local, mut for_local) = mpsc::unbounded_channel();
    local_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_remote.send(c);
    })));
    remote_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_local.send(c);
    })));
    let (remote_tracks_tx, mut remote_tracks_rx) = mpsc::unbounded_channel();
    remote_pc.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = remote_tracks_tx.send((event.transceiver.mid(), track));
        }
    })));

    // Remote offers audio + camera + applicationsharing-video (sendonly) first!
    let remote_mic = factory.create_audio_track(
        "remote-mic",
        NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
    );
    remote_pc
        .add_transceiver(
            MediaStreamTrack::Audio(remote_mic),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendRecv,
                stream_ids: vec!["remote-mic".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();
    remote_pc
        .add_transceiver_for_media(
            MediaType::Video,
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::Inactive,
                stream_ids: vec![],
                send_encodings: vec![],
            },
        )
        .unwrap();
    let remote_share_src = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        true,
    );
    let remote_share_track = factory.create_video_track("remote-screen", remote_share_src.clone());
    let remote_share_tx = remote_pc
        .add_transceiver(
            MediaStreamTrack::Video(remote_share_track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["screen".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();

    let offer = remote_pc
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    let offer_sdp = offer.to_string();
    remote_pc.set_local_description(offer).await.unwrap();
    let mut remote_plan = OfferPlan::default();
    remote_plan.screen_share_mids.push("2".into());
    let teams_offer = sdp::to_teams_offer(&offer_sdp, &remote_plan, &mut || 1000)
        .unwrap()
        .sdp;

    let local_mic = factory.create_audio_track(
        "local-mic",
        NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
    );
    let answered = answer_offer_with(
        &local_pc,
        Some(&local_mic),
        &teams_offer,
        None,
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    let mut plan = answered.remote.plan();
    remember_share_mids(&mut plan, &answered.remote);
    let camera_mid = answered.camera_mid.unwrap_or_else(|| CAMERA_MID.into());
    let share_mid = answered.receiving_share_mid.expect("receiving share mid");
    remote_pc
        .set_remote_description(local_pc.current_local_description().unwrap())
        .await
        .unwrap();

    let l_relay = local_pc.clone();
    let r_relay = remote_pc.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_remote.recv() => { let _ = r_relay.add_ice_candidate(c).await; }
                Some(c) = for_local.recv() => { let _ = l_relay.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });

    let (updates, _updates_rx) = mpsc::unbounded_channel();
    let local_hub = VideoHub::new(updates.clone());
    let mut local_video = LocalVideo::new(&factory, VideoMode::Pattern, local_hub, updates);
    let camera_line = local_pc
        .transceivers()
        .into_iter()
        .find(|t| t.mid().as_deref() == Some(camera_mid.as_str()))
        .unwrap();
    local_video
        .set_lines(VideoLines {
            camera: camera_line,
            share: None,
        })
        .unwrap();

    // Local takes over presentation on the remote-created share line!
    attach_share_line(
        &local_pc,
        &factory,
        &mut local_video,
        &plan,
        Some(&camera_mid),
    )
    .unwrap();
    let screen_source = ShareSource {
        id: 1,
        kind: ShareKind::Screen,
        title: "Test screen".into(),
        camera: None,
    };
    local_video.start_share(&screen_source).unwrap();
    let (browser_offer, signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    local_video.apply_pending_share_parameters().unwrap();

    remote_share_tx
        .set_direction(RtpTransceiverDirection::RecvOnly)
        .unwrap();
    let _ = remote_share_tx.sender().set_track(None);
    let remote_offer = sdp::from_teams_offer(&signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_offer.browser_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_ans = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_ans_sdp = remote_ans.to_string();
    remote_pc.set_local_description(remote_ans).await.unwrap();
    let teams_ans = sdp::to_teams_answer(&remote_ans_sdp, &remote_offer, &mut || 2000)
        .unwrap()
        .sdp;
    apply_answer(&local_pc, &teams_ans, &signaled, &browser_offer)
        .await
        .unwrap();

    let remote_track = timeout(Duration::from_secs(10), async {
        while let Some((mid, track)) = remote_tracks_rx.recv().await {
            if mid.as_deref() == Some(share_mid.as_str()) {
                return track;
            }
        }
        panic!("no remote track");
    })
    .await
    .expect("remote receives share track");
    let (r_updates, _r_rx) = mpsc::unbounded_channel();
    let remote_hub = VideoHub::new(r_updates);
    let remote_router = VideoRouter::default();
    remote_router.set(&share_mid, Some(VideoKey::Screen));
    let remote_counters = Arc::new(VideoCounters::default());
    let remote_pump = spawn_video_pump(
        remote_track,
        share_mid.clone(),
        remote_router,
        remote_hub,
        remote_counters.clone(),
    );

    let delivered = timeout(Duration::from_secs(10), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < 5 {
            tick.tick().await;
        }
    })
    .await;

    remote_pump.abort();
    relay.abort();
    local_video.stop_all();
    local_pc.close();
    remote_pc.close();
    assert!(delivered.is_ok(), "remote failed to decode frames!");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "real two-peer media loopback; run with --ignored"]
async fn one_to_one_rejected_takeover_keeps_receiving_remote_share() {
    use super::escalation::{attach_share_line, undo_change};
    use super::peer_sdp::{
        Change, apply_answer, build_same_peer_offer, remember_share_mids, rollback_offer,
    };
    use crate::call::Layout;
    use crate::screen::{ShareKind, ShareSource};
    use crate::video_layout::{CAMERA_MID, VideoLines};
    use crate::video_send::{LocalVideo, VideoMode};
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::stats::RtcStats;

    let factory = crate::devices::shared_factory();
    let local_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let remote_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();

    let (to_remote, mut for_remote) = mpsc::unbounded_channel();
    let (to_local, mut for_local) = mpsc::unbounded_channel();
    local_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_remote.send(c);
    })));
    remote_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_local.send(c);
    })));
    let (local_tracks_tx, mut local_tracks_rx) = mpsc::unbounded_channel();
    local_pc.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = local_tracks_tx.send((event.transceiver.mid(), track));
        }
    })));
    let (remote_tracks_tx, mut remote_tracks_rx) = mpsc::unbounded_channel();
    remote_pc.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = remote_tracks_tx.send((event.transceiver.mid(), track));
        }
    })));

    // Remote offers audio + inactive camera + active applicationsharing-video (sendonly).
    let remote_mic = factory.create_audio_track(
        "remote-mic",
        NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
    );
    remote_pc
        .add_transceiver(
            MediaStreamTrack::Audio(remote_mic),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendRecv,
                stream_ids: vec!["remote-mic".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();
    remote_pc
        .add_transceiver_for_media(
            MediaType::Video,
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::Inactive,
                stream_ids: vec![],
                send_encodings: vec![],
            },
        )
        .unwrap();
    let remote_share_src = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        true,
    );
    let remote_share_track = factory.create_video_track("remote-screen", remote_share_src.clone());
    let remote_share_tx = remote_pc
        .add_transceiver(
            MediaStreamTrack::Video(remote_share_track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["screen".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();
    let h264_codecs: Vec<_> = factory
        .get_rtp_sender_capabilities(MediaType::Video)
        .codecs
        .into_iter()
        .filter(|c| {
            let mime = c.mime_type.to_ascii_lowercase();
            mime == "video/h264" || mime == "video/rtx"
        })
        .collect();
    remote_share_tx.set_codec_preferences(h264_codecs).unwrap();

    let offer = remote_pc
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    let offer_sdp = offer.to_string();
    remote_pc.set_local_description(offer).await.unwrap();
    let mut remote_plan = OfferPlan::default();
    remote_plan.screen_share_mids.push("2".into());
    let teams_offer = sdp::to_teams_offer(&offer_sdp, &remote_plan, &mut || 1000)
        .unwrap()
        .sdp;

    let local_mic = factory.create_audio_track(
        "local-mic",
        NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
    );
    let answered = answer_offer_with(
        &local_pc,
        Some(&local_mic),
        &teams_offer,
        None,
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    let mut plan = answered.remote.plan();
    remember_share_mids(&mut plan, &answered.remote);
    let camera_mid = answered.camera_mid.unwrap_or_else(|| CAMERA_MID.into());
    let share_mid = answered.receiving_share_mid.expect("receiving share mid");
    remote_pc
        .set_remote_description(local_pc.current_local_description().unwrap())
        .await
        .unwrap();

    let l_relay = local_pc.clone();
    let r_relay = remote_pc.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_remote.recv() => { let _ = r_relay.add_ice_candidate(c).await; }
                Some(c) = for_local.recv() => { let _ = l_relay.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });

    let (_handle, control) = crate::control::call_channel();
    let local_hub = control.video.clone();
    let preview_hub = VideoHub::new(control.updates());
    let mut local_video =
        LocalVideo::new(&factory, VideoMode::Pattern, preview_hub, control.updates());
    let camera_line = local_pc
        .transceivers()
        .into_iter()
        .find(|t| t.mid().as_deref() == Some(camera_mid.as_str()))
        .unwrap();
    local_video
        .set_lines(VideoLines {
            camera: camera_line,
            share: None,
        })
        .unwrap();

    let local_share_track = timeout(Duration::from_secs(10), async {
        while let Some((mid, track)) = local_tracks_rx.recv().await {
            if mid.as_deref() == Some(share_mid.as_str()) {
                return track;
            }
        }
        panic!("no local track for remote share");
    })
    .await
    .expect("local receives remote share track");
    let local_router = VideoRouter::default();
    local_router.set(&share_mid, Some(VideoKey::Screen));
    let local_counters = Arc::new(VideoCounters::default());
    let local_pump = spawn_video_pump(
        local_share_track,
        share_mid.clone(),
        local_router.clone(),
        local_hub.clone(),
        local_counters.clone(),
    );

    let mut remote_pictures = Pictures {
        sink: LocalSink::new(remote_share_src, None),
        hub: local_hub.clone(),
        counters: local_counters.clone(),
    };
    remote_pictures
        .send_until("initial remote share", 70, false)
        .await;

    let inbound_video_packets = |pc: PeerConnection| async move {
        let mut total = 0u64;
        for entry in pc.get_stats().await.unwrap() {
            if let RtcStats::InboundRtp(inbound) = entry
                && inbound.stream.kind == "video"
            {
                total += inbound.received.packets_received;
            }
        }
        total
    };
    let packets_before = inbound_video_packets(local_pc.clone()).await;
    assert!(
        packets_before > 0,
        "expected inbound video packets before takeover"
    );

    // Phase 1: Local attempts takeover on the active remote share line (while
    // current_remote_description is an Offer), then peer rejects with 415.
    attach_share_line(
        &local_pc,
        &factory,
        &mut local_video,
        &plan,
        Some(&camera_mid),
    )
    .unwrap();
    let screen_source = ShareSource {
        id: 1,
        kind: ShareKind::Screen,
        title: "Test screen".into(),
        camera: None,
    };
    local_video.start_share(&screen_source).unwrap();
    let (browser_offer, signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    local_video.apply_pending_share_parameters().unwrap();
    let local_share_dir = sdp::parse(&browser_offer)
        .unwrap()
        .media
        .into_iter()
        .find(|line| line.mid() == Some(share_mid.as_str()))
        .and_then(|line| line.direction().map(str::to_owned));
    assert_eq!(local_share_dir.as_deref(), Some("sendrecv"));
    let signaled_share = sdp::parse(&signaled.sdp)
        .unwrap()
        .media
        .into_iter()
        .find(|line| line.value("label") == Some("applicationsharing-video"))
        .expect("signaled share m-line");
    assert_eq!(signaled_share.direction(), Some("sendonly"));
    assert!(
        signaled_share
            .values("rtpmap")
            .all(|v| v.to_ascii_lowercase().contains("h264")
                || v.to_ascii_lowercase().contains("rtx")),
        "adopted share line must offer H.264/RTX only"
    );

    // Peer rejects with 415 NotAcceptableLocally; roll back locally while remote keeps sending.
    rollback_offer(&local_pc).await;
    undo_change(Change::Share(true), &mut local_video, &control);
    local_hub.drain();

    let frames_after_rollback_start = local_counters.received.load(Ordering::Relaxed);
    let packets_after_rollback_start = inbound_video_packets(local_pc.clone()).await;
    remote_pictures
        .send_until("remote share after 415 rollback (remote offer)", 190, false)
        .await;
    let frames_after_rollback_end = local_counters.received.load(Ordering::Relaxed);
    let packets_after_rollback_end = inbound_video_packets(local_pc.clone()).await;
    assert!(
        packets_after_rollback_end > packets_after_rollback_start,
        "inbound video packets stalled after rollback: before={packets_after_rollback_start}, after={packets_after_rollback_end}"
    );
    assert!(
        frames_after_rollback_end > frames_after_rollback_start,
        "decoded frames stalled after rollback: before={frames_after_rollback_start}, after={frames_after_rollback_end}"
    );

    // Phase 2: Local sends an offer that remote answers (so current_remote_description
    // is now an Answer), then local attempts takeover and gets another 415 rollback.
    let (noop_browser, noop_signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        false,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    let noop_remote_offer = sdp::from_teams_offer(&noop_signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&noop_remote_offer.browser_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let noop_ans = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let noop_ans_sdp = noop_ans.to_string();
    remote_pc.set_local_description(noop_ans).await.unwrap();
    let noop_teams_ans = sdp::to_teams_answer(&noop_ans_sdp, &noop_remote_offer, &mut || 1500)
        .unwrap()
        .sdp;
    apply_answer(&local_pc, &noop_teams_ans, &noop_signaled, &noop_browser)
        .await
        .unwrap();

    attach_share_line(
        &local_pc,
        &factory,
        &mut local_video,
        &plan,
        Some(&camera_mid),
    )
    .unwrap();
    local_video.start_share(&screen_source).unwrap();
    let _ = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    local_video.apply_pending_share_parameters().unwrap();
    rollback_offer(&local_pc).await;
    undo_change(Change::Share(true), &mut local_video, &control);
    local_hub.drain();
    remote_pictures
        .send_until(
            "remote share after 415 rollback (remote answer)",
            110,
            false,
        )
        .await;

    // Phase 3: Local retries takeover and remote ACCEPTS (`recvonly`).
    attach_share_line(
        &local_pc,
        &factory,
        &mut local_video,
        &plan,
        Some(&camera_mid),
    )
    .unwrap();
    local_video.start_share(&screen_source).unwrap();
    let (browser_offer, signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        true,
        &camera_mid,
        None,
        local_video.share_mid(),
        None,
    )
    .await
    .unwrap();
    local_video.apply_pending_share_parameters().unwrap();

    remote_share_tx
        .set_direction(RtpTransceiverDirection::RecvOnly)
        .unwrap();
    let _ = remote_share_tx.sender().set_track(None);
    let remote_offer = sdp::from_teams_offer(&signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_offer.browser_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_ans = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_ans_sdp = remote_ans.to_string();
    remote_pc.set_local_description(remote_ans).await.unwrap();
    let teams_ans = sdp::to_teams_answer(&remote_ans_sdp, &remote_offer, &mut || 2000)
        .unwrap()
        .sdp;
    apply_answer(&local_pc, &teams_ans, &signaled, &browser_offer)
        .await
        .unwrap();

    let remote_track = timeout(Duration::from_secs(10), async {
        while let Some((mid, track)) = remote_tracks_rx.recv().await {
            if mid.as_deref() == Some(share_mid.as_str()) {
                return track;
            }
        }
        panic!("no remote track after accepted takeover");
    })
    .await
    .expect("remote receives local share track after accepted takeover");
    let (r_updates, _r_rx) = mpsc::unbounded_channel();
    let remote_hub = VideoHub::new(r_updates);
    let remote_router = VideoRouter::default();
    remote_router.set(&share_mid, Some(VideoKey::Screen));
    let remote_counters = Arc::new(VideoCounters::default());
    let remote_pump = spawn_video_pump(
        remote_track,
        share_mid.clone(),
        remote_router,
        remote_hub,
        remote_counters.clone(),
    );
    let delivered = timeout(Duration::from_secs(10), async {
        let mut tick = interval(Duration::from_millis(50));
        while remote_counters.received.load(Ordering::Relaxed) < 5 {
            tick.tick().await;
        }
    })
    .await;

    remote_pump.abort();
    local_pump.abort();
    relay.abort();
    local_video.stop_all();
    local_pc.close();
    remote_pc.close();
    assert!(
        delivered.is_ok(),
        "remote failed to decode frames after accepted takeover!"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_to_one_outbound_audio_survives_inactive_reoffer_during_hold() {
    use super::peer_sdp::{
        Change, apply_answer, apply_hold_answer, build_same_peer_offer, create_offer,
        remember_share_mids,
    };
    use crate::audio_io::{AudioMode, AudioSetup};
    use crate::call::Layout;
    use crate::devices::DeviceChoice;
    use crate::hold::{INACTIVE, direction_of, is_hold};
    use crate::mic_processing::MicSettings;
    use crate::video_layout::CAMERA_MID;
    use libwebrtc::data_channel::DataChannelInit;
    use libwebrtc::stats::RtcStats;

    async fn audio_packets(pc: &PeerConnection) -> (u64, u64) {
        let mut outbound = 0u64;
        let mut inbound = 0u64;
        for entry in pc.get_stats().await.unwrap() {
            match entry {
                RtcStats::OutboundRtp(out) if out.stream.kind == "audio" => {
                    outbound += out.sent.packets_sent;
                }
                RtcStats::InboundRtp(inc) if inc.stream.kind == "audio" => {
                    inbound += inc.received.packets_received;
                }
                _ => {}
            }
        }
        (outbound, inbound)
    }

    async fn wait_audio_delta(
        phase: &str,
        local: &PeerConnection,
        remote: &PeerConnection,
        min_delta: u64,
    ) {
        let (l_out0, l_in0) = audio_packets(local).await;
        let (_, r_in0) = audio_packets(remote).await;
        let result = timeout(Duration::from_secs(8), async {
            let mut tick = interval(Duration::from_millis(50));
            loop {
                tick.tick().await;
                let (l_out, l_in) = audio_packets(local).await;
                let (_, r_in) = audio_packets(remote).await;
                if l_out >= l_out0 + min_delta
                    && l_in >= l_in0 + min_delta
                    && r_in >= r_in0 + min_delta
                {
                    return;
                }
            }
        })
        .await;
        let (l_out, l_in) = audio_packets(local).await;
        let (_, r_in) = audio_packets(remote).await;
        assert!(
            result.is_ok(),
            "{phase}: audio stalled (local out {l_out0}->{l_out}, local in {l_in0}->{l_in}, remote in {r_in0}->{r_in})"
        );
    }

    let factory = crate::devices::shared_factory();
    let local_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let remote_pc = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let (to_remote, mut for_remote) = mpsc::unbounded_channel();
    let (to_local, mut for_local) = mpsc::unbounded_channel();
    local_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_remote.send(c);
    })));
    remote_pc.on_ice_candidate(Some(Box::new(move |c| {
        let _ = to_local.send(c);
    })));

    let local_audio = AudioSetup::start(
        &factory,
        AudioMode::Tone,
        440.0,
        &DeviceChoice::SystemDefault,
        &DeviceChoice::SystemDefault,
        MicSettings::default(),
    );
    let remote_audio = AudioSetup::start(
        &factory,
        AudioMode::Tone,
        520.0,
        &DeviceChoice::SystemDefault,
        &DeviceChoice::SystemDefault,
        MicSettings::default(),
    );
    local_audio.set_track_enabled(true);
    remote_audio.set_track_enabled(true);

    // Initial outgoing 1:1 call (audio 0 + inactive video 1).
    let initial = create_offer(
        &local_pc,
        &factory,
        &local_audio.track,
        Layout::OneToOne,
        None,
    )
    .await
    .unwrap();
    let mut plan = initial.plan.clone();
    let remote_init = sdp::from_teams_offer(&initial.signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_init.browser_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    remote_pc
        .add_track(
            MediaStreamTrack::Audio(remote_audio.track.clone()),
            &["mic"],
        )
        .unwrap();
    let remote_ans = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_ans_sdp = remote_ans.to_string();
    remote_pc.set_local_description(remote_ans).await.unwrap();
    let mut next_ssrc = 2000u32;
    let mut ssrc = || {
        next_ssrc += 1;
        next_ssrc
    };
    let teams_ans = sdp::to_teams_answer(&remote_ans_sdp, &remote_init, &mut ssrc)
        .unwrap()
        .sdp;
    apply_answer(
        &local_pc,
        &teams_ans,
        &initial.signaled,
        &initial.browser_offer,
    )
    .await
    .unwrap();

    let (l_relay, r_relay) = (local_pc.clone(), remote_pc.clone());
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_remote.recv() => { let _ = r_relay.add_ice_candidate(c).await; }
                Some(c) = for_local.recv() => { let _ = l_relay.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });

    // Remote adds a data channel (just like Teams Desktop adds `m=x-data` in 1:1 calls).
    let _remote_dc = remote_pc
        .create_data_channel("main-channel", DataChannelInit::default())
        .unwrap();
    let dc_offer = remote_pc
        .create_offer(OfferOptions {
            offer_to_receive_audio: true,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .unwrap();
    let dc_offer_sdp = dc_offer.to_string();
    remote_pc.set_local_description(dc_offer).await.unwrap();
    let dc_teams = sdp::to_teams_offer(&dc_offer_sdp, &plan, &mut ssrc)
        .unwrap()
        .sdp;
    let dc_answered = answer_offer_with(
        &local_pc,
        None,
        &dc_teams,
        Some(&plan),
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    remote_pc
        .set_remote_description(local_pc.current_local_description().unwrap())
        .await
        .unwrap();
    assert!(dc_answered.answer_sdp.contains("m=x-data "));

    wait_audio_delta("initial connected", &local_pc, &remote_pc, 20).await;

    // Phase 1: Local puts 1:1 call on Hold.
    local_audio.set_track_enabled(false);
    let mut held_camera_mid = None;
    let (hold_browser, hold_signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        true,
        false,
        false,
        CAMERA_MID,
        held_camera_mid.as_deref(),
        None,
        None,
    )
    .await
    .unwrap();
    let hold_wire = sdp::parse(&hold_signaled.sdp).unwrap();
    assert!(
        hold_wire.media.iter().any(|m| m.kind == "x-data"),
        "expected x-data line in 1:1 hold offer"
    );
    assert!(
        hold_wire
            .media
            .iter()
            .filter(|m| m.port != "0")
            .all(|m| m.direction() == Some(INACTIVE)),
        "every active m-line including x-data must be inactive on 1:1 hold: {}",
        hold_signaled.sdp
    );

    let remote_hold_offer = sdp::from_teams_offer(&hold_signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_hold_offer.browser_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_hold_ans = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_hold_ans_sdp = remote_hold_ans.to_string();
    remote_pc
        .set_local_description(remote_hold_ans)
        .await
        .unwrap();
    let teams_hold_ans = crate::hold::all_inactive(
        &sdp::to_teams_answer(&remote_hold_ans_sdp, &remote_hold_offer, &mut ssrc)
            .unwrap()
            .sdp,
    );
    apply_hold_answer(
        &local_pc,
        &teams_hold_ans,
        &hold_signaled,
        &hold_browser,
        &Change::hold(),
        Some(CAMERA_MID),
        &mut held_camera_mid,
    )
    .await
    .unwrap();

    // While locally held, remote starts sharing (`m=audio a=inactive`, `m=video share a=sendonly`),
    // mirroring Teams Desktop's `reneg-15-remote-offer.sdp`.
    let remote_share_src = NativeVideoSource::new(
        VideoResolution {
            width: WIDTH,
            height: HEIGHT,
        },
        true,
    );
    let remote_share_track = factory.create_video_track("remote-screen", remote_share_src);
    let remote_share_tx = remote_pc
        .add_transceiver(
            MediaStreamTrack::Video(remote_share_track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["screen".into()],
                send_encodings: vec![],
            },
        )
        .unwrap();
    let share_reoffer = remote_pc
        .create_offer(OfferOptions::default())
        .await
        .unwrap();
    // Mirror held audio as `a=inactive` (and drop remote audio SSRCs just like Teams Desktop).
    let mut share_reoffer_parsed = sdp::parse(&share_reoffer.to_string()).unwrap();
    for line in &mut share_reoffer_parsed.media {
        if line.kind == "audio" {
            line.attributes.retain(|a| {
                !matches!(
                    a.name.as_str(),
                    "ssrc"
                        | "ssrc-group"
                        | "msid"
                        | "sendrecv"
                        | "sendonly"
                        | "recvonly"
                        | "inactive"
                )
            });
            line.attributes.push(Attribute::with_value("inactive", ""));
        }
    }
    let share_reoffer_sdp = sdp::write(&share_reoffer_parsed).replace("a=inactive:", "a=inactive");
    remote_pc
        .set_local_description(
            SessionDescription::parse(&share_reoffer_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    let remote_share_mid = remote_share_tx.mid().expect("share mid");
    let mut remote_plan = plan.clone();
    remote_plan.screen_share_mids.push(remote_share_mid.clone());
    let teams_share_reoffer = sdp::to_teams_offer(&share_reoffer_sdp, &remote_plan, &mut ssrc)
        .unwrap()
        .sdp;
    assert_eq!(
        direction_of(&teams_share_reoffer, "0").as_deref(),
        Some(INACTIVE)
    );

    let hold_share_answered = answer_offer_with(
        &local_pc,
        None,
        &teams_share_reoffer,
        Some(&plan),
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        true,
    )
    .await
    .unwrap();
    remember_share_mids(&mut plan, &hold_share_answered.remote);
    let hold_ans_wire = sdp::parse(&hold_share_answered.answer_sdp).unwrap();
    assert!(is_hold(&hold_share_answered.answer_sdp).unwrap());
    assert!(
        hold_ans_wire
            .media
            .iter()
            .filter(|m| m.port != "0")
            .all(|m| m.direction() == Some(INACTIVE)),
        "every active m-line including x-data must be inactive on 1:1 hold answer: {}",
        hold_share_answered.answer_sdp
    );
    let remote_heard_hold_ans = sdp::to_browser_answer(
        &hold_share_answered.answer_sdp,
        &sdp::to_teams_offer(&share_reoffer_sdp, &remote_plan, &mut ssrc).unwrap(),
        &share_reoffer_sdp,
    )
    .unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_heard_hold_ans, SdpType::Answer).unwrap(),
        )
        .await
        .unwrap();

    // Local clicks Resume -> outbound AND inbound audio must resume flowing!
    let (resume_browser, resume_signaled) = build_same_peer_offer(
        &local_pc,
        &plan,
        Layout::OneToOne,
        false,
        false,
        false,
        CAMERA_MID,
        held_camera_mid.as_deref(),
        None,
        None,
    )
    .await
    .unwrap();
    let remote_resume_offer = sdp::from_teams_offer(&resume_signaled.sdp).unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_resume_offer.browser_sdp, SdpType::Offer).unwrap(),
        )
        .await
        .unwrap();
    // Remote audio transceiver answers sendrecv on resume.
    for t in remote_pc.transceivers() {
        if t.mid().as_deref() == Some("0") {
            let _ = t.set_direction(RtpTransceiverDirection::SendRecv);
        }
    }
    let remote_resume_ans = remote_pc
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    let remote_resume_ans_sdp = remote_resume_ans.to_string();
    remote_pc
        .set_local_description(remote_resume_ans)
        .await
        .unwrap();
    let teams_resume_ans =
        sdp::to_teams_answer(&remote_resume_ans_sdp, &remote_resume_offer, &mut ssrc)
            .unwrap()
            .sdp;
    apply_hold_answer(
        &local_pc,
        &teams_resume_ans,
        &resume_signaled,
        &resume_browser,
        &Change::Resume,
        Some(CAMERA_MID),
        &mut held_camera_mid,
    )
    .await
    .unwrap();
    local_audio.set_track_enabled(true);

    wait_audio_delta(
        "after local Hold -> remote inactive-audio re-offer -> Resume",
        &local_pc,
        &remote_pc,
        20,
    )
    .await;

    // Phase 2: Remote Hold (`hold=false`) -> Remote Resume also keeps outbound audio alive.
    // Simulate Teams Desktop holding on the wire (`a=inactive` on all lines) while keeping
    // the synthetic libwebrtc remote_pc's own AudioSendStream alive (just like real Teams Desktop
    // restarts audio when resuming).
    remote_audio.set_track_enabled(false);
    let remote_hold_reoffer = remote_pc
        .create_offer(OfferOptions {
            offer_to_receive_audio: true,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .unwrap();
    let remote_hold_reoffer_sdp = remote_hold_reoffer.to_string();
    remote_pc
        .set_local_description(remote_hold_reoffer)
        .await
        .unwrap();
    let remote_hold_signaled =
        sdp::to_teams_offer(&remote_hold_reoffer_sdp, &remote_plan, &mut ssrc).unwrap();
    let teams_remote_hold = crate::hold::all_inactive(&remote_hold_signaled.sdp);
    let remote_hold_answered = answer_offer_with(
        &local_pc,
        None,
        &teams_remote_hold,
        Some(&plan),
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    local_audio.set_track_enabled(false);
    assert!(is_hold(&remote_hold_answered.answer_sdp).unwrap());
    assert!(
        sdp::parse(&remote_hold_answered.answer_sdp)
            .unwrap()
            .media
            .iter()
            .filter(|m| m.port != "0")
            .all(|m| m.direction() == Some(INACTIVE)),
        "remote hold answer must mirror inactive on all active lines including x-data: {}",
        remote_hold_answered.answer_sdp
    );
    assert_eq!(
        direction_of(
            &local_pc.current_local_description().unwrap().to_string(),
            "0"
        )
        .as_deref(),
        Some("sendrecv"),
        "local PeerConnection keeps audio sendrecv internally during remote hold"
    );
    let remote_heard_rh_ans = crate::hold::keep_media_running(
        &sdp::to_browser_answer(
            &remote_hold_answered.answer_sdp,
            &remote_hold_signaled,
            &remote_hold_reoffer_sdp,
        )
        .unwrap(),
        &remote_hold_reoffer_sdp,
    );
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_heard_rh_ans, SdpType::Answer).unwrap(),
        )
        .await
        .unwrap();

    // Remote resumes audio (`sendrecv`).
    remote_audio.set_track_enabled(true);
    let remote_resumed = remote_pc
        .create_offer(OfferOptions {
            offer_to_receive_audio: true,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        })
        .await
        .unwrap();
    let remote_resumed_sdp = remote_resumed.to_string();
    remote_pc
        .set_local_description(remote_resumed)
        .await
        .unwrap();
    let remote_resumed_signaled =
        sdp::to_teams_offer(&remote_resumed_sdp, &remote_plan, &mut ssrc).unwrap();
    let remote_resumed_answered = answer_offer_with(
        &local_pc,
        None,
        &remote_resumed_signaled.sdp,
        Some(&plan),
        AnswerVideo::Receive,
        None,
        None,
        false,
        None,
        false,
        false,
        false,
    )
    .await
    .unwrap();
    let remote_heard_rr_ans = sdp::to_browser_answer(
        &remote_resumed_answered.answer_sdp,
        &remote_resumed_signaled,
        &remote_resumed_sdp,
    )
    .unwrap();
    remote_pc
        .set_remote_description(
            SessionDescription::parse(&remote_heard_rr_ans, SdpType::Answer).unwrap(),
        )
        .await
        .unwrap();
    local_audio.set_track_enabled(true);

    wait_audio_delta(
        "after remote Hold -> remote Resume",
        &local_pc,
        &remote_pc,
        20,
    )
    .await;

    relay.abort();
    local_pc.close();
    remote_pc.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incoming_one_to_one_start_share_negotiates_cleanly_with_real_ice_in_all_three_states() {
    use super::escalation::attach_share_line;
    use super::peer_sdp::{
        Gathered, apply_answer, build_same_peer_offer, open_data_channel, remember_share_mid,
        remember_share_mids,
    };
    use crate::call::Layout;
    use crate::screen::{ShareKind, ShareSource};
    use crate::video_layout::{CAMERA_MID, VideoLines};
    use crate::video_send::{LocalVideo, VideoMode};
    use libwebrtc::audio_source::native::NativeAudioSource;
    use libwebrtc::data_channel::DataChannelInit;

    async fn run_state(case: &str, mode: u8) {
        let factory = crate::devices::shared_factory();
        let local_pc = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let remote_pc = factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap();
        let local_gathered = Gathered::default();
        let candidate_sink = local_gathered.clone();
        let (to_remote, mut for_remote) = mpsc::unbounded_channel();
        let (to_local, mut for_local) = mpsc::unbounded_channel();
        local_pc.on_ice_candidate(Some(Box::new(move |c| {
            if c.sdp_mline_index() == 0 {
                candidate_sink.push(c.candidate());
            }
            let _ = to_remote.send(c);
        })));
        let local_done = local_gathered.complete.clone();
        local_pc.on_ice_gathering_state_change(Some(Box::new(move |state| {
            if state == IceGatheringState::Complete {
                local_done.store(true, Ordering::SeqCst);
            }
        })));
        remote_pc.on_ice_candidate(Some(Box::new(move |c| {
            let _ = to_local.send(c);
        })));

        // Step 1: Remote (Teams Desktop) initiates incoming 1:1 with audio_0 + video_1.
        let remote_mic = factory.create_audio_track(
            "remote-mic",
            NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
        );
        remote_pc
            .add_transceiver(
                MediaStreamTrack::Audio(remote_mic),
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["remote-mic".into()],
                    send_encodings: vec![],
                },
            )
            .unwrap();
        remote_pc
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::RecvOnly,
                    stream_ids: vec![],
                    send_encodings: vec![],
                },
            )
            .unwrap();
        let mut next_ssrc = 3000u32;
        let mut ssrc = || {
            next_ssrc += 1;
            next_ssrc
        };
        let both_ways = OfferOptions {
            offer_to_receive_audio: true,
            offer_to_receive_video: true,
            ..OfferOptions::default()
        };

        let init_offer = remote_pc.create_offer(both_ways.clone()).await.unwrap();
        let init_offer_sdp = init_offer
            .to_string()
            .replace("a=group:BUNDLE 0 1", "a=group:BUNDLE audio_0 video_1")
            .replace("a=mid:0\r\n", "a=mid:audio_0\r\n")
            .replace("a=mid:1\r\n", "a=mid:video_1\r\n");
        remote_pc
            .set_local_description(
                SessionDescription::parse(&init_offer_sdp, SdpType::Offer).unwrap(),
            )
            .await
            .unwrap();
        let init_teams = sdp::to_teams_offer(&init_offer_sdp, &OfferPlan::default(), &mut ssrc)
            .unwrap()
            .sdp;

        let local_mic = factory.create_audio_track(
            "local-mic",
            NativeAudioSource::new(AudioSourceOptions::default(), 48_000, 1, 100),
        );
        let answered = answer_offer_with(
            &local_pc,
            Some(&local_mic),
            &init_teams,
            None,
            AnswerVideo::Receive,
            None,
            None,
            false,
            Some(&local_gathered),
            false,
            false,
            false,
        )
        .await
        .unwrap();
        let mut plan = answered.remote.plan();
        let camera_mid = answered.camera_mid.unwrap_or_else(|| CAMERA_MID.into());
        remote_pc
            .set_remote_description(local_pc.current_local_description().unwrap())
            .await
            .unwrap();

        let (l_relay, r_relay) = (local_pc.clone(), remote_pc.clone());
        let relay = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(c) = for_remote.recv() => { let _ = r_relay.add_ice_candidate(c).await; }
                    Some(c) = for_local.recv() => { let _ = l_relay.add_ice_candidate(c).await; }
                    else => break,
                }
            }
        });

        let last_bundle_mid = |sdp: &str| -> String {
            sdp.lines()
                .find_map(|l| l.strip_prefix("a=group:BUNDLE "))
                .and_then(|rest| rest.split_whitespace().last())
                .expect("BUNDLE line")
                .to_string()
        };

        // Step 2: Remote sends reneg-01 adding data_2 (just like Teams Desktop).
        let _dc = remote_pc
            .create_data_channel("main-channel", DataChannelInit::default())
            .unwrap();
        let reneg1 = remote_pc.create_offer(both_ways.clone()).await.unwrap();
        let raw_data_mid = last_bundle_mid(&reneg1.to_string());
        let reneg1_sdp = reneg1
            .to_string()
            .replace(
                &format!("a=group:BUNDLE audio_0 video_1 {raw_data_mid}"),
                "a=group:BUNDLE audio_0 video_1 data_2",
            )
            .replace(&format!("a=mid:{raw_data_mid}\r\n"), "a=mid:data_2\r\n");
        remote_pc
            .set_local_description(SessionDescription::parse(&reneg1_sdp, SdpType::Offer).unwrap())
            .await
            .unwrap();
        let reneg1_teams = sdp::to_teams_offer(&reneg1_sdp, &plan, &mut ssrc)
            .unwrap()
            .sdp;
        let _ = answer_offer_with(
            &local_pc,
            None,
            &reneg1_teams,
            Some(&plan),
            AnswerVideo::Receive,
            None,
            None,
            false,
            Some(&local_gathered),
            false,
            false,
            false,
        )
        .await
        .unwrap();
        remote_pc
            .set_remote_description(local_pc.current_local_description().unwrap())
            .await
            .unwrap();

        let (_handle, control) = crate::control::call_channel();
        let mut local_video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            control.video.clone(),
            control.updates(),
        );
        let camera_line = local_pc
            .transceivers()
            .into_iter()
            .find(|t| t.mid().as_deref() == Some(camera_mid.as_str()))
            .unwrap();
        local_video
            .set_lines(VideoLines {
                camera: camera_line,
                share: None,
            })
            .unwrap();

        // Optional Step 3: Remote shares on appsharing_3 (cases b & c) and optionally stops (case b).
        let mut remote_share_tx = None;
        if mode >= 1 {
            let src = NativeVideoSource::new(
                VideoResolution {
                    width: WIDTH,
                    height: HEIGHT,
                },
                true,
            );
            let tr = factory.create_video_track("remote-screen", src);
            let tx = remote_pc
                .add_transceiver(
                    MediaStreamTrack::Video(tr),
                    RtpTransceiverInit {
                        direction: RtpTransceiverDirection::SendOnly,
                        stream_ids: vec!["screen".into()],
                        send_encodings: vec![],
                    },
                )
                .unwrap();
            let offer = remote_pc.create_offer(both_ways.clone()).await.unwrap();
            let raw_mid = last_bundle_mid(&offer.to_string());
            let offer_sdp = offer
                .to_string()
                .replace(
                    &format!("a=group:BUNDLE audio_0 video_1 data_2 {raw_mid}"),
                    "a=group:BUNDLE audio_0 video_1 data_2 appsharing_3",
                )
                .replace(&format!("a=mid:{raw_mid}\r\n"), "a=mid:appsharing_3\r\n");
            remote_pc
                .set_local_description(
                    SessionDescription::parse(&offer_sdp, SdpType::Offer).unwrap(),
                )
                .await
                .unwrap();
            let mut rplan = plan.clone();
            rplan.screen_share_mids.push("appsharing_3".into());
            let teams = sdp::to_teams_offer(&offer_sdp, &rplan, &mut ssrc)
                .unwrap()
                .sdp;
            let ans = answer_offer_with(
                &local_pc,
                None,
                &teams,
                Some(&plan),
                AnswerVideo::Receive,
                None,
                None,
                false,
                Some(&local_gathered),
                false,
                false,
                false,
            )
            .await
            .unwrap();
            remember_share_mids(&mut plan, &ans.remote);
            super::peer_sdp::adopt_negotiated_share(
                &local_pc,
                &factory,
                &ans.remote,
                &mut local_video,
            )
            .unwrap();
            remote_pc
                .set_remote_description(local_pc.current_local_description().unwrap())
                .await
                .unwrap();
            remote_share_tx = Some(tx);

            if mode == 1 {
                // Remote stops sharing with port 0.
                remote_share_tx.as_ref().unwrap().stop().unwrap();
                let stop_offer = remote_pc.create_offer(both_ways.clone()).await.unwrap();
                let stop_sdp = stop_offer.to_string();
                remote_pc.set_local_description(stop_offer).await.unwrap();
                let stop_teams = sdp::to_teams_offer(&stop_sdp, &rplan, &mut ssrc)
                    .unwrap()
                    .sdp;
                let stop_ans = answer_offer_with(
                    &local_pc,
                    None,
                    &stop_teams,
                    Some(&plan),
                    AnswerVideo::Receive,
                    None,
                    None,
                    false,
                    Some(&local_gathered),
                    false,
                    false,
                    false,
                )
                .await
                .unwrap();
                remember_share_mids(&mut plan, &stop_ans.remote);
                local_video.forget_stopped_share_line();
                remote_pc
                    .set_remote_description(local_pc.current_local_description().unwrap())
                    .await
                    .unwrap();
            }
        }

        // Wait briefly so real ICE gathering finishes on local_pc.
        let _ = local_gathered.candidates().await;

        // Step 4: Local clicks StartShare!
        if !local_video.has_share_line() {
            attach_share_line(
                &local_pc,
                &factory,
                &mut local_video,
                &plan,
                Some(&camera_mid),
            )
            .unwrap();
        }
        let screen_source = ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: "Test screen".into(),
            camera: None,
        };
        local_video.start_share(&screen_source).unwrap();
        let (browser_offer, signaled) = build_same_peer_offer(
            &local_pc,
            &plan,
            Layout::OneToOne,
            false,
            false,
            true,
            &camera_mid,
            None,
            local_video.share_mid(),
            Some(&local_gathered),
        )
        .await
        .unwrap();
        local_video.apply_pending_share_parameters().unwrap();
        if let Some(mid) = local_video.share_mid() {
            remember_share_mid(&mut plan, &mid);
        }

        let parsed = sdp::parse(&signaled.sdp).unwrap();
        let port = parsed.media[0].port.as_str();
        assert_ne!(port, "0", "{case}: audio port must be live");
        let data = parsed
            .media
            .iter()
            .find(|m| m.kind == "x-data")
            .expect("x-data line");
        assert_eq!(data.port, port, "{case}: x-data port matches bundle");
        assert_eq!(
            data.values("candidate").count(),
            0,
            "{case}: x-data must not carry a=candidate lines! sdp:\n{}",
            signaled.sdp
        );
        assert!(
            !data.has("end-of-candidates"),
            "{case}: x-data must not carry end-of-candidates! sdp:\n{}",
            signaled.sdp
        );
        let share = parsed
            .media
            .iter()
            .find(|m| m.port != "0" && m.value("label") == Some("applicationsharing-video"))
            .expect("active share line");
        assert_eq!(share.port, port, "{case}: share port matches bundle");
        assert_eq!(share.value("rtcp"), Some(port), "{case}: share rtcp port");
        assert_eq!(share.direction(), Some("sendonly"), "{case}");
        assert_eq!(share.value("setup"), Some("active"), "{case}");
        assert!(
            share.values("rtpmap").all(|v| {
                let lower = v.to_ascii_lowercase();
                lower.contains("h264") || lower.contains("rtx")
            }),
            "{case}: share must offer H.264/RTX only: {:?}",
            share.values("rtpmap").collect::<Vec<_>>()
        );
        assert!(
            share
                .values("fmtp")
                .any(|v| v.contains("max-fs=8160;max-mbps=135000;max-fps=1500")),
            "{case}: share must advertise 1080p15 H.264 capability"
        );
        let main_video = parsed
            .media
            .iter()
            .find(|m| m.value("label") == Some("main-video"))
            .expect("main-video line");
        assert!(
            main_video
                .values("fmtp")
                .all(|v| !v.contains("max-fs=8160")),
            "{case}: main-video must not receive share 1080p fmtp overrides"
        );

        // Remote PeerConnection accepts our Teams offer and answers!
        if mode == 2
            && let Some(tx) = remote_share_tx.as_ref()
        {
            let _ = tx.set_direction(RtpTransceiverDirection::RecvOnly);
            let _ = tx.sender().set_track(None);
        }
        let remote_seen = sdp::from_teams_offer(&signaled.sdp).unwrap();
        remote_pc
            .set_remote_description(
                SessionDescription::parse(&remote_seen.browser_sdp, SdpType::Offer).unwrap(),
            )
            .await
            .unwrap_or_else(|e| panic!("{case}: remote rejected offer: {e}"));
        let remote_ans = remote_pc
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        let remote_ans_sdp = remote_ans.to_string();
        remote_pc.set_local_description(remote_ans).await.unwrap();
        let teams_ans = sdp::to_teams_answer(&remote_ans_sdp, &remote_seen, &mut ssrc)
            .unwrap()
            .sdp;
        apply_answer(&local_pc, &teams_ans, &signaled, &browser_offer)
            .await
            .unwrap_or_else(|e| panic!("{case}: local rejected answer: {e}"));

        let _ = open_data_channel;
        relay.abort();
        local_video.stop_all();
        local_pc.close();
        remote_pc.close();
    }

    run_state("(a) never shared", 0).await;
    run_state("(b) remote shared then stopped", 1).await;
    run_state("(c) active remote share takeover", 2).await;
}
