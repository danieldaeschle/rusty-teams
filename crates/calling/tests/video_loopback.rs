use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use calling::video_frame::{VideoHub, VideoKey};
use calling::video_layout::VideoRouter;
use calling::video_pattern::{PatternKind, pattern_frame, spawn_pattern};
use calling::video_receive::{VideoCounters, spawn_video_pump};
use calling::video_send::LocalSink;
use calling::{CallUpdate, devices::shared_factory};
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::stats::RtcStats;
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_source::native::NativeVideoSource;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, sleep, timeout};

fn codec_only(capabilities: Vec<RtpCodecCapability>, mime: &str) -> Vec<RtpCodecCapability> {
    capabilities
        .into_iter()
        .filter(|codec| {
            codec.mime_type.eq_ignore_ascii_case(mime)
                || codec.mime_type.eq_ignore_ascii_case("video/rtx")
        })
        .collect()
}

async fn run_codec_loopback(mime: &str, min_frames: usize) {
    let factory = shared_factory();
    let sender = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let receiver = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();

    let (to_receiver, mut for_receiver) = mpsc::unbounded_channel::<IceCandidate>();
    let (to_sender, mut for_sender) = mpsc::unbounded_channel::<IceCandidate>();
    sender.on_ice_candidate(Some(Box::new(move |candidate| {
        let _ = to_receiver.send(candidate);
    })));
    receiver.on_ice_candidate(Some(Box::new(move |candidate| {
        let _ = to_sender.send(candidate);
    })));
    let (track_sender, mut tracks) = mpsc::unbounded_channel::<RtcVideoTrack>();
    receiver.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = track_sender.send(track);
        }
    })));

    let (width, height) = PatternKind::Camera.size();
    let source = NativeVideoSource::new(VideoResolution { width, height }, false);
    let track = factory.create_video_track("camera", source.clone());
    let transceiver = sender
        .add_transceiver(
            MediaStreamTrack::Video(track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["camera".into()],
                send_encodings: Vec::new(),
            },
        )
        .unwrap();
    let preferred = codec_only(
        factory.get_rtp_sender_capabilities(MediaType::Video).codecs,
        mime,
    );
    assert!(
        preferred
            .iter()
            .any(|codec| codec.mime_type.eq_ignore_ascii_case(mime)),
        "expected sender capability for {mime}"
    );
    transceiver.set_codec_preferences(preferred).unwrap();
    let pattern = spawn_pattern(LocalSink::new(source, None), PatternKind::Camera, None);

    let offer = sender.create_offer(OfferOptions::default()).await.unwrap();
    sender.set_local_description(offer.clone()).await.unwrap();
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

    let sender_relay = sender.clone();
    let receiver_relay = receiver.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(candidate) = for_receiver.recv() => { let _ = receiver_relay.add_ice_candidate(candidate).await; }
                Some(candidate) = for_sender.recv() => { let _ = sender_relay.add_ice_candidate(candidate).await; }
                else => break,
            }
        }
    });

    let remote_track = timeout(Duration::from_secs(15), tracks.recv())
        .await
        .expect("video track")
        .expect("track");
    let (updates, mut ready) = mpsc::unbounded_channel();
    let hub = VideoHub::new(updates);
    let router = VideoRouter::default();
    router.set("0", Some(VideoKey::Person("8:orgid:loopback".into())));
    let counters = Arc::new(VideoCounters::default());
    let pump = spawn_video_pump(
        remote_track,
        "0".into(),
        router,
        hub.clone(),
        counters.clone(),
    );

    let mut pictures = 0;
    let mut last = None;
    let collect = async {
        while pictures < min_frames {
            let Some(CallUpdate::VideoReady) = ready.recv().await else {
                break;
            };
            for (key, picture) in hub.drain() {
                assert_eq!(key, VideoKey::Person("8:orgid:loopback".into()));
                pictures += 1;
                last = Some(picture);
            }
        }
    };
    timeout(Duration::from_secs(20), collect)
        .await
        .expect("pictures within 20 s");
    sleep(Duration::from_millis(200)).await;

    let mut decoder_implementation = String::new();
    let mut power_efficient_decoder = false;
    let mut frames_decoded = 0;
    let mut total_decode_time_s = 0.0;
    for entry in receiver.get_stats().await.expect("receiver stats") {
        if let RtcStats::InboundRtp(inbound) = entry
            && inbound.stream.kind == "video"
        {
            decoder_implementation = inbound.inbound.decoder_implementation;
            power_efficient_decoder = inbound.inbound.power_efficient_decoder;
            frames_decoded = inbound.inbound.frames_decoded;
            total_decode_time_s = inbound.inbound.total_decode_time;
        }
    }

    let picture = last.unwrap();
    assert_eq!((picture.width, picture.height), (width, height));
    assert_eq!(picture.bgra.len(), (width * height * 4) as usize);
    let bright = picture
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[0] > 150 && pixel[1] > 150 && pixel[2] > 150)
        .count();
    assert!(
        bright > 1000,
        "the moving square is visible ({bright} bright pixels) for {mime}"
    );
    assert!(counters.received.load(Ordering::Relaxed) >= min_frames as u64);
    assert!(
        !decoder_implementation.is_empty(),
        "expected non-empty decoderImplementation for {mime}"
    );
    eprintln!(
        "[{mime}] decoder='{decoder_implementation}' power_efficient={power_efficient_decoder} frames_decoded={frames_decoded} total_decode_time={total_decode_time_s:.4}s"
    );

    pump.abort();
    pattern.abort();
    relay.abort();
    let _ = pump.await;
    let _ = pattern.await;
    let _ = relay.await;
    sender.close();
    receiver.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generated_h264_stream_survives_the_pipeline_to_bgra_pictures() {
    run_codec_loopback("video/h264", 20).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generated_av1_stream_survives_the_pipeline_to_bgra_pictures() {
    run_codec_loopback("video/av1", 10).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generated_vp9_stream_survives_the_pipeline_to_bgra_pictures() {
    run_codec_loopback("video/vp9", 10).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h264_decoder_handles_mid_stream_resolution_change() {
    const PHASE_SMALL_FIRST: u8 = 0;
    const PHASE_LARGE: u8 = 1;
    const PHASE_SMALL_AGAIN: u8 = 2;

    let factory = shared_factory();
    let sender = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let receiver = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();

    let (to_receiver, mut for_receiver) = mpsc::unbounded_channel::<IceCandidate>();
    let (to_sender, mut for_sender) = mpsc::unbounded_channel::<IceCandidate>();
    sender.on_ice_candidate(Some(Box::new(move |candidate| {
        let _ = to_receiver.send(candidate);
    })));
    receiver.on_ice_candidate(Some(Box::new(move |candidate| {
        let _ = to_sender.send(candidate);
    })));
    let (track_sender, mut tracks) = mpsc::unbounded_channel::<RtcVideoTrack>();
    receiver.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = track_sender.send(track);
        }
    })));

    let (small_width, small_height) = PatternKind::Camera.size();
    let (large_width, large_height) = PatternKind::Screen.size();
    let source = NativeVideoSource::new(
        VideoResolution {
            width: large_width,
            height: large_height,
        },
        false,
    );
    let track = factory.create_video_track("reschange", source.clone());
    let transceiver = sender
        .add_transceiver(
            MediaStreamTrack::Video(track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["reschange".into()],
                send_encodings: Vec::new(),
            },
        )
        .unwrap();
    transceiver
        .set_codec_preferences(codec_only(
            factory.get_rtp_sender_capabilities(MediaType::Video).codecs,
            "video/h264",
        ))
        .unwrap();

    // Closed-loop phase control: advance resolution only after the receiver
    // actually decodes the current resolution, avoiding open-loop timing races.
    let phase = Arc::new(AtomicU8::new(PHASE_SMALL_FIRST));
    let feeder_phase = phase.clone();
    let mut sink = LocalSink::new(source, None);
    let feeder = tokio::spawn(async move {
        let mut tick = 0u32;
        let mut interval = tokio::time::interval(Duration::from_millis(33));
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let kind = if feeder_phase.load(Ordering::Relaxed) == PHASE_LARGE {
                PatternKind::Screen
            } else {
                PatternKind::Camera
            };
            sink.push(pattern_frame(kind, tick));
            tick = tick.wrapping_add(1);
        }
    });

    let offer = sender.create_offer(OfferOptions::default()).await.unwrap();
    sender.set_local_description(offer.clone()).await.unwrap();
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

    let sender_relay = sender.clone();
    let receiver_relay = receiver.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(candidate) = for_receiver.recv() => { let _ = receiver_relay.add_ice_candidate(candidate).await; }
                Some(candidate) = for_sender.recv() => { let _ = sender_relay.add_ice_candidate(candidate).await; }
                else => break,
            }
        }
    });

    let remote_track = timeout(Duration::from_secs(15), tracks.recv())
        .await
        .expect("video track")
        .expect("track");
    let (updates, mut ready) = mpsc::unbounded_channel();
    let hub = VideoHub::new(updates);
    let router = VideoRouter::default();
    // VideoKey::Screen allows up to 2560px so 1280x720 is not downscaled.
    router.set("0", Some(VideoKey::Screen));
    let counters = Arc::new(VideoCounters::default());
    let pump = spawn_video_pump(
        remote_track,
        "0".into(),
        router,
        hub.clone(),
        counters.clone(),
    );

    let mut done = false;
    let collect = async {
        while !done {
            let Some(CallUpdate::VideoReady) = ready.recv().await else {
                break;
            };
            for (_key, picture) in hub.drain() {
                match phase.load(Ordering::Relaxed) {
                    PHASE_SMALL_FIRST
                        if (picture.width, picture.height) == (small_width, small_height) =>
                    {
                        phase.store(PHASE_LARGE, Ordering::Relaxed);
                    }
                    PHASE_LARGE
                        if (picture.width, picture.height) == (large_width, large_height) =>
                    {
                        phase.store(PHASE_SMALL_AGAIN, Ordering::Relaxed);
                    }
                    PHASE_SMALL_AGAIN
                        if (picture.width, picture.height) == (small_width, small_height) =>
                    {
                        done = true;
                    }
                    _ => {}
                }
            }
        }
    };
    timeout(Duration::from_secs(20), collect)
        .await
        .expect("resolution switch 640x360 -> 1280x720 -> 640x360 within 20 s");

    pump.abort();
    feeder.abort();
    relay.abort();
    let _ = pump.await;
    let _ = feeder.await;
    let _ = relay.await;
    sender.close();
    receiver.close();
}
