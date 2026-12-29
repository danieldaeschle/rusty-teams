//! Sound of another person goes through the playout hook on its way to the speaker.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use libwebrtc::audio_source::native::NativeAudioSource;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use tokio::sync::mpsc;

const SAMPLE_RATE: u32 = 48_000;
const FRAME_SAMPLES: u32 = SAMPLE_RATE / 100;

static LOUD_FRAMES: AtomicUsize = AtomicUsize::new(0);
static SILENCES: AtomicUsize = AtomicUsize::new(0);

fn count(samples: &mut [i16], channels: usize) {
    assert_eq!(samples.len() % channels, 0);
    if samples.is_empty() {
        SILENCES.fetch_add(1, Ordering::Relaxed);
    }
    if samples.iter().any(|sample| sample.unsigned_abs() > 1000) {
        LOUD_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn received_sound_goes_through_the_playout_hook() {
    webrtc_sys::playout_hook::set_playout_hook(Some(count));
    let factory = calling::devices::shared_factory();
    let connect = || {
        factory
            .create_peer_connection(RtcConfiguration::default())
            .unwrap()
    };
    let (sender, receiver) = (connect(), connect());
    let (to_receiver, mut for_receiver) = mpsc::unbounded_channel::<IceCandidate>();
    let (to_sender, mut for_sender) = mpsc::unbounded_channel::<IceCandidate>();
    sender.on_ice_candidate(Some(Box::new(move |c| drop(to_receiver.send(c)))));
    receiver.on_ice_candidate(Some(Box::new(move |c| drop(to_sender.send(c)))));

    let source = NativeAudioSource::new(AudioSourceOptions::default(), SAMPLE_RATE, 1, 0);
    let track = factory.create_audio_track("voice", source.clone());
    sender.add_track(track.into(), &["voice"]).unwrap();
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

    let mut position = 0_u32;
    for _ in 0..1500 {
        while let Ok(candidate) = for_receiver.try_recv() {
            let _ = receiver.add_ice_candidate(candidate).await;
        }
        while let Ok(candidate) = for_sender.try_recv() {
            let _ = sender.add_ice_candidate(candidate).await;
        }
        let data: Vec<i16> = (position..position + FRAME_SAMPLES)
            .map(|index| {
                let time = index as f32 / SAMPLE_RATE as f32;
                ((std::f32::consts::TAU * 440.0 * time).sin() * 9000.0) as i16
            })
            .collect();
        position += FRAME_SAMPLES;
        let _ = source
            .capture_frame(&AudioFrame {
                data: data.into(),
                sample_rate: SAMPLE_RATE,
                num_channels: 1,
                samples_per_channel: FRAME_SAMPLES,
            })
            .await;
        if LOUD_FRAMES.load(Ordering::Relaxed) >= 20 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The voice stops, and the call goes on.
    let before_the_end = SILENCES.load(Ordering::Relaxed);
    for _ in 0..1000 {
        if SILENCES.load(Ordering::Relaxed) > before_the_end {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let silences = SILENCES.load(Ordering::Relaxed) - before_the_end;
    webrtc_sys::playout_hook::set_playout_hook(None);
    sender.close();
    receiver.close();
    let heard = LOUD_FRAMES.load(Ordering::Relaxed);
    assert!(heard >= 20, "only {heard} frames reached the hook");
    assert_eq!(silences, 1, "the end of the sound is reported once");
}
