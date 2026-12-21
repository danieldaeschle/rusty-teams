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
