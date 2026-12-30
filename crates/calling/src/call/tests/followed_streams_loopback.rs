use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::devices::shared_factory;
use crate::hold::reject_line;
use crate::sdp::{Attribute, OfferPlan, from_teams_offer, parse, to_teams_offer, write};
use crate::video_frame::{VideoHub, VideoKey};
use crate::video_layout::VideoRouter;
use crate::video_pattern::{PatternKind, spawn_pattern};
use crate::video_receive::{VideoCounters, spawn_video_pump};
use crate::video_send::LocalSink;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_source::native::NativeVideoSource;
use tokio::sync::mpsc;
use tokio::time::sleep;

use super::followed_streams::{InboundVideo, follow_streams};
use super::stats::collect_stats;

/// The offer as Teams desktop writes it: a range of stream ids that starts `below` the one sent.
fn teams_offer(browser: &str, below: u32) -> String {
    let offer = to_teams_offer(
        browser,
        &OfferPlan {
            screen_share_mids: vec!["1".into()],
            ..OfferPlan::default()
        },
        &mut || 1000,
    )
    .unwrap();
    let mut teams = parse(&offer.sdp).unwrap();
    let camera = &mut teams.media[0];
    assert_eq!(camera.value("label"), Some("main-video"));
    let sent: u32 = camera
        .value("ssrc")
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let first = sent - below;
    camera.attributes.retain(|line| {
        !["ssrc", "ssrc-group", "x-ssrc-range", "msid"].contains(&line.name.as_str())
    });
    camera.attributes.push(Attribute::with_value(
        "x-ssrc-range",
        format!("{first}-{}", first + 99),
    ));
    camera.attributes.push(Attribute::with_value(
        "ssrc-group",
        format!("FID {first} {}", first + 50),
    ));
    write(&teams)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_camera_shows_whichever_announced_stream_id_teams_sends() {
    let factory = shared_factory();
    let sender = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let receiver = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let (to_receiver, mut for_receiver) = mpsc::unbounded_channel::<IceCandidate>();
    let (to_sender, mut for_sender) = mpsc::unbounded_channel::<IceCandidate>();
    sender.on_ice_candidate(Some(Box::new(move |c| drop(to_receiver.send(c)))));
    receiver.on_ice_candidate(Some(Box::new(move |c| drop(to_sender.send(c)))));
    let (track_sender, mut tracks) = mpsc::unbounded_channel::<RtcVideoTrack>();
    receiver.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = track_sender.send(track);
        }
    })));
    let (width, height) = PatternKind::Camera.size();
    let source = NativeVideoSource::new(VideoResolution { width, height }, false);
    let track = factory.create_video_track("camera", source.clone());
    sender
        .add_transceiver(
            MediaStreamTrack::Video(track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["camera".into()],
                send_encodings: Vec::new(),
            },
        )
        .unwrap();
    // The line our own share goes out on: it carries the same payload types as the camera.
    sender
        .add_transceiver_for_media(
            MediaType::Video,
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::RecvOnly,
                stream_ids: Vec::new(),
                send_encodings: Vec::new(),
            },
        )
        .unwrap();
    let pattern = spawn_pattern(LocalSink::new(source, None), PatternKind::Camera, None);
    let (sender_relay, receiver_relay) = (sender.clone(), receiver.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_receiver.recv() => { let _ = receiver_relay.add_ice_candidate(c).await; }
                Some(c) = for_sender.recv() => { let _ = sender_relay.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });
    let (updates, _ready) = mpsc::unbounded_channel();
    let hub = VideoHub::new(updates);
    let router = VideoRouter::default();
    router.set("0", Some(VideoKey::Person("8:orgid:loopback".into())));
    let counters = Arc::new(VideoCounters::default());
    let mut results = Vec::new();
    for below in [0, 0, 1, 1, 7, 0] {
        let offer = sender.create_offer(OfferOptions::default()).await.unwrap();
        sender.set_local_description(offer.clone()).await.unwrap();
        let offer = from_teams_offer(&teams_offer(&offer.to_string(), below))
            .unwrap()
            .browser_sdp;
        let offer = SessionDescription::parse(&offer, SdpType::Offer).unwrap();
        receiver.set_remote_description(offer).await.unwrap();
        let answer = receiver
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        receiver
            .set_local_description(answer.clone())
            .await
            .unwrap();
        sender.set_remote_description(answer).await.unwrap();
        while let Ok(track) = tracks.try_recv() {
            spawn_video_pump(
                track,
                "0".into(),
                router.clone(),
                hub.clone(),
                counters.clone(),
            );
        }
        // On a busy machine the first connection alone can take longer than the ten looks below.
        for _ in 0..150 {
            if collect_stats(&receiver, &[])
                .await
                .inbound_video
                .iter()
                .any(|stream| stream.last_packet_ms > 0.)
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
        for _ in 0..10 {
            sleep(Duration::from_millis(200)).await;
            let inbound = collect_stats(&receiver, &[]).await.inbound_video;
            follow_streams(&receiver, &inbound).await.unwrap();
        }
        let before = counters.published.load(Ordering::Relaxed);
        let mut shown = 0;
        for _ in 0..100 {
            sleep(Duration::from_millis(200)).await;
            shown = counters.published.load(Ordering::Relaxed) - before;
            if shown > 10 {
                break;
            }
        }
        results.push((below, shown));
    }
    pattern.abort();
    sender.close();
    receiver.close();
    assert!(
        results.iter().all(|(_, shown)| *shown > 10),
        "pictures shown in 20 s per offer: {results:?}"
    );
}

/// The description with every stream id 7 below the one that is sent.
fn seven_below(browser: &str) -> String {
    let mut description = parse(browser).unwrap();
    for line in &mut description.media {
        for attribute in &mut line.attributes {
            if let Some(value) = attribute.value.as_mut()
                && ["ssrc", "ssrc-group"].contains(&attribute.name.as_str())
            {
                *value = value
                    .split(' ')
                    .map(|part| {
                        part.parse::<u32>()
                            .map_or(part.to_owned(), |id| id.wrapping_sub(7).to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }
    }
    write(&description)
}

/// The other person's last description is an answer, and our own camera is on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_camera_shows_after_our_own_offer_and_ours_keeps_sending() {
    let factory = shared_factory();
    let us = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let them = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let (to_us, mut for_us) = mpsc::unbounded_channel::<IceCandidate>();
    let (to_them, mut for_them) = mpsc::unbounded_channel::<IceCandidate>();
    them.on_ice_candidate(Some(Box::new(move |c| drop(to_us.send(c)))));
    us.on_ice_candidate(Some(Box::new(move |c| drop(to_them.send(c)))));
    let mut patterns = Vec::new();
    let mut turn_camera_on = |peer: &PeerConnection| {
        let (width, height) = PatternKind::Camera.size();
        let source = NativeVideoSource::new(VideoResolution { width, height }, false);
        let track = factory.create_video_track("camera", source.clone());
        peer.add_track(MediaStreamTrack::Video(track), &["camera"])
            .unwrap();
        let sink = LocalSink::new(source, None);
        patterns.push(spawn_pattern(sink, PatternKind::Camera, None));
    };
    turn_camera_on(&us);
    let both_ways = OfferOptions {
        offer_to_receive_video: true,
        ..OfferOptions::default()
    };
    let offer = us.create_offer(both_ways).await.unwrap();
    us.set_local_description(offer.clone()).await.unwrap();
    them.set_remote_description(offer).await.unwrap();
    turn_camera_on(&them);
    let answer = them.create_answer(AnswerOptions::default()).await.unwrap();
    them.set_local_description(answer.clone()).await.unwrap();
    let answer = seven_below(&answer.to_string());
    let answer = SessionDescription::parse(&answer, SdpType::Answer).unwrap();
    us.set_remote_description(answer).await.unwrap();
    let (us_relay, them_relay) = (us.clone(), them.clone());
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(c) = for_us.recv() => { let _ = us_relay.add_ice_candidate(c).await; }
                Some(c) = for_them.recv() => { let _ = them_relay.add_ice_candidate(c).await; }
                else => break,
            }
        }
    });
    let mut moves = Vec::new();
    for _ in 0..50 {
        sleep(Duration::from_millis(200)).await;
        let inbound = collect_stats(&us, &[]).await.inbound_video;
        moves.extend(follow_streams(&us, &inbound).await.unwrap());
        if !moves.is_empty() {
            break;
        }
    }
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].2, moves[0].1.wrapping_add(7));
    let decoded = async |peer: &PeerConnection| {
        let video = collect_stats(peer, &[]).await.video;
        video.inbound_frames_decoded
    };
    let both_decoded = async || (decoded(&us).await, decoded(&them).await);
    let before = both_decoded().await;
    let mut after = before;
    let keeps_coming = |after: (u64, u64)| after.0 > before.0 + 10 && after.1 > before.1 + 10;
    // A busy machine needs longer for the first key frame and the pictures after it.
    for _ in 0..150 {
        if keeps_coming(after) {
            break;
        }
        sleep(Duration::from_millis(200)).await;
        after = both_decoded().await;
    }
    let settled = collect_stats(&us, &[]).await.inbound_video;
    assert!(follow_streams(&us, &settled).await.unwrap().is_empty());
    for pattern in patterns {
        pattern.abort();
    }
    us.close();
    them.close();
    assert!(
        keeps_coming(after),
        "decoded here and there: {before:?} then {after:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_we_refused_stays_refused() {
    let factory = shared_factory();
    let us = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let them = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let (width, height) = PatternKind::Camera.size();
    let source = NativeVideoSource::new(VideoResolution { width, height }, false);
    let track = factory.create_video_track("camera", source);
    them.add_track(MediaStreamTrack::Video(track), &["camera"])
        .unwrap();
    them.add_transceiver_for_media(
        MediaType::Video,
        RtpTransceiverInit {
            direction: RtpTransceiverDirection::SendRecv,
            stream_ids: Vec::new(),
            send_encodings: Vec::new(),
        },
    )
    .unwrap();
    let offer = them.create_offer(OfferOptions::default()).await.unwrap();
    let offer =
        SessionDescription::parse(&seven_below(&offer.to_string()), SdpType::Offer).unwrap();
    us.set_remote_description(offer).await.unwrap();
    let refused = us
        .transceivers()
        .into_iter()
        .find(|line| line.mid().as_deref() == Some("1"))
        .unwrap();
    refused.stop().unwrap();
    let answer = us.create_answer(AnswerOptions::default()).await.unwrap();
    let answer = reject_line(&answer.to_string(), "1");
    let answer = SessionDescription::parse(&answer, SdpType::Answer).unwrap();
    us.set_local_description(answer).await.unwrap();
    let ports = || {
        let local = us.current_local_description().unwrap().to_string();
        let ports: Vec<bool> = parse(&local)
            .unwrap()
            .media
            .iter()
            .map(|line| line.port != "0")
            .collect();
        ports
    };
    assert_eq!(ports(), [true, false]);
    let remote = parse(&us.current_remote_description().unwrap().to_string()).unwrap();
    let named: u32 = remote.media[0]
        .value("ssrc")
        .unwrap()
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let inbound = [InboundVideo {
        mid: "0".into(),
        ssrc: named + 7,
        last_packet_ms: 9000.0,
        frames_decoded: 30,
    }];
    let moves = follow_streams(&us, &inbound).await.unwrap();
    assert_eq!(moves, [("0".to_owned(), named, named + 7)]);
    assert_eq!(ports(), [true, false]);
    assert!(
        us.transceivers()
            .iter()
            .all(|line| line.mid().as_deref() != Some("1")
                || line.direction() == RtpTransceiverDirection::Stopped)
    );
    us.close();
    them.close();
}
