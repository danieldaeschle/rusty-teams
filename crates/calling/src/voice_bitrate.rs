//! How many bits our Opus stream takes: 48 kbit/s from the fmtp parameters we give libwebrtc
//! (`sdp::VOICE_BITRATE`), and more while the connection carries it (ADR 0118). Nothing of this is
//! signaled.

use std::time::{Duration, Instant};

use libwebrtc::prelude::{MediaStreamTrack, PeerConnection};
use libwebrtc::rtp_sender::RtpSender;

use crate::error::{Error, Result};
use crate::health::{HealthCounters, VoiceReport};
use crate::sdp::VOICE_BITRATE;
use crate::timeline::Timeline;

const RAISED_BPS: u64 = 64_000;
const CLEAR_LOSS_PERCENT: f64 = 1.;
const CLEAR_ROUND_TRIP_MS: f64 = 250.;
const TIGHT_LOSS_PERCENT: f64 = 3.;
const TIGHT_ROUND_TRIP_MS: f64 = 400.;
const CLEAR_FOR: Duration = Duration::from_secs(10);
/// After it had to go back once: the raise itself may have been too much.
const CLEAR_AGAIN_FOR: Duration = Duration::from_secs(60);
/// The other side reports about every five seconds. During a hold it does not, and its last report
/// says nothing about the connection any more.
const REPORT_LASTS: Duration = Duration::from_secs(12);
/// A call looks every two seconds. Nobody knows what happened in a longer gap.
const LONGEST_GAP: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub(crate) struct VoiceBitrate {
    clear_since: Option<Instant>,
    looked_at: Option<Instant>,
    /// The count of reports, and since when it stands there.
    reports: Option<(u64, Instant)>,
    raised: bool,
    went_back: bool,
    last_error: Option<String>,
}

impl VoiceBitrate {
    pub(crate) fn observe(&mut self, now: Instant, health: &HealthCounters) {
        let report = health
            .voice_report
            .filter(|report| self.is_new(now, report));
        let loss_percent = report.map(|report| report.loss_percent);
        // More for the voice would come out of the picture.
        let tight = loss_percent.is_some_and(|loss| loss > TIGHT_LOSS_PERCENT)
            || health.round_trip_ms > TIGHT_ROUND_TRIP_MS
            || health.video_lacks_bandwidth;
        if tight && self.raised {
            self.raised = false;
            self.went_back = true;
        }
        let gap = self
            .looked_at
            .replace(now)
            .is_some_and(|at| now.saturating_duration_since(at) > LONGEST_GAP);
        let clear = !tight
            && loss_percent.is_some_and(|loss| loss <= CLEAR_LOSS_PERCENT)
            && health.round_trip_ms <= CLEAR_ROUND_TRIP_MS;
        if !clear || gap {
            self.clear_since = None;
        }
        if !clear {
            return;
        }
        let clear_for = now.saturating_duration_since(*self.clear_since.get_or_insert(now));
        self.raised |= clear_for
            >= match self.went_back {
                true => CLEAR_AGAIN_FOR,
                false => CLEAR_FOR,
            };
    }

    fn is_new(&mut self, now: Instant, report: &VoiceReport) -> bool {
        match self.reports {
            Some((count, since)) if count == report.reports => {
                count > 0 && now.saturating_duration_since(since) <= REPORT_LASTS
            }
            _ => {
                self.reports = Some((report.reports, now));
                report.reports > 0
            }
        }
    }

    pub(crate) fn apply(&mut self, peer: &PeerConnection, timeline: &Timeline) {
        match self.set(peer) {
            Ok(None) => {}
            Ok(Some(bitrate)) => {
                self.last_error = None;
                timeline.record("voice bitrate", format!("{} kbit/s", bitrate / 1000));
            }
            Err(error) => {
                let detail = error.to_string();
                if self.last_error.as_ref() != Some(&detail) {
                    timeline.record("voice bitrate failed", detail.clone());
                    self.last_error = Some(detail);
                }
            }
        }
    }

    /// The new bitrate when that changed something.
    fn set(&self, peer: &PeerConnection) -> Result<Option<u64>> {
        let Some(sender) = voice_sender(peer) else {
            return Ok(None);
        };
        let ours = || {
            let remote = peer.current_remote_description();
            remote.is_some_and(|remote| bitrate_is_ours(&remote.to_string()))
        };
        let wanted = (self.raised && ours()).then_some(RAISED_BPS);
        let mut parameters = sender.parameters();
        let Some(encoding) = parameters.encodings.first_mut() else {
            return Ok(None);
        };
        if encoding.max_bitrate == wanted {
            return Ok(None);
        }
        encoding.max_bitrate = wanted;
        sender
            .set_parameters(parameters)
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        Ok(Some(wanted.unwrap_or(VOICE_BITRATE)))
    }
}

fn voice_sender(peer: &PeerConnection) -> Option<RtpSender> {
    peer.senders()
        .into_iter()
        .find(|sender| matches!(sender.track(), Some(MediaStreamTrack::Audio(_))))
}

/// A bitrate that Teams names stays (`sdp::with_opus_send_quality`), but the bitrate of the sender
/// would win over it. With a lower playback rate the other side hears nothing of the extra bits.
fn bitrate_is_ours(remote: &str) -> bool {
    let ours = [
        format!("maxaveragebitrate={VOICE_BITRATE}"),
        "maxplaybackrate=48000".to_owned(),
    ];
    remote
        .lines()
        .filter(|line| line.starts_with("a=fmtp:"))
        .any(|line| {
            let parameters: Vec<&str> = line.split([' ', ';']).map(str::trim).collect();
            ours.iter()
                .all(|wanted| parameters.contains(&wanted.as_str()))
        })
}

#[cfg(test)]
mod tests {
    use libwebrtc::prelude::*;
    use libwebrtc::session_description::{SdpType, SessionDescription};
    use tokio::sync::mpsc;

    use super::*;

    struct Watched {
        voice: VoiceBitrate,
        now: Instant,
        reports: u64,
    }

    impl Watched {
        fn new() -> Self {
            Watched {
                voice: VoiceBitrate::default(),
                now: Instant::now(),
                reports: 0,
            }
        }

        /// One look every two seconds, as in a call.
        fn watch(&mut self, seconds: u64, health: &HealthCounters) -> bool {
            for _ in 0..seconds / 2 {
                self.voice.observe(self.now, health);
                self.now += Duration::from_secs(2);
            }
            self.voice.raised
        }

        fn hear(&mut self, seconds: u64, loss_percent: f64) -> bool {
            for _ in 0..seconds / 2 {
                self.reports += 1;
                let reports = self.reports;
                self.watch(2, &health(loss_percent, reports));
            }
            self.voice.raised
        }
    }

    fn health(loss_percent: f64, reports: u64) -> HealthCounters {
        HealthCounters {
            round_trip_ms: 40.,
            voice_report: Some(VoiceReport {
                loss_percent,
                reports,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_clear_connection_gets_more_after_ten_seconds() {
        let mut call = Watched::new();
        assert!(!call.hear(10, 0.4));
        assert!(call.hear(2, 0.4));
    }

    #[test]
    fn loss_delay_and_a_picture_without_room_take_it_back_at_once_and_for_a_minute() {
        let clear = health(0., 100);
        for tight in [
            health(4., 100),
            HealthCounters {
                round_trip_ms: 500.,
                ..clear
            },
            HealthCounters {
                video_lacks_bandwidth: true,
                ..clear
            },
        ] {
            let mut call = Watched::new();
            assert!(call.hear(12, 0.));
            assert!(!call.watch(2, &tight), "{tight:?}");
            assert!(!call.hear(60, 0.), "{tight:?} was a moment ago");
            assert!(call.hear(2, 0.));
        }
    }

    #[test]
    fn a_little_loss_keeps_what_there_is() {
        let mut call = Watched::new();
        assert!(!call.hear(60, 2.));
        assert!(call.hear(12, 0.));
        assert!(call.hear(60, 2.));
    }

    #[test]
    fn nothing_is_known_without_a_new_report_of_the_other_side() {
        let without = HealthCounters {
            voice_report: None,
            ..health(0., 0)
        };
        assert!(!Watched::new().watch(60, &without));
        assert!(!Watched::new().watch(60, &health(0., 0)));
        let mut on_hold = Watched::new();
        on_hold.watch(2, &health(2., 1));
        assert!(!on_hold.watch(60, &health(2., 1)));
        let mut old_report = Watched::new();
        old_report.watch(10, &health(0., 1));
        old_report.now += Duration::from_secs(60);
        assert!(!old_report.watch(10, &health(0., 2)), "the gap counts not");
    }

    #[test]
    fn a_limit_of_teams_stays() {
        let line = |teams: &str| crate::sdp::with_opus_send_quality(&format!("a=fmtp:111 {teams}"));
        assert!(bitrate_is_ours(&line("usedtx=1")));
        assert!(!bitrate_is_ours(&line("maxaveragebitrate=32000")));
        assert!(!bitrate_is_ours(&line("maxplaybackrate=16000;usedtx=1")));
        assert!(!bitrate_is_ours(""));
    }

    /// Bytes per packet of the voice that leaves `peer`, which is the same on a busy machine.
    async fn packet_size(peer: &PeerConnection) -> f64 {
        let sent = async || {
            let stats = peer.get_stats().await.unwrap();
            stats
                .iter()
                .find_map(|entry| match entry {
                    libwebrtc::stats::RtcStats::OutboundRtp(outbound) => {
                        Some((outbound.sent.bytes_sent, outbound.sent.packets_sent))
                    }
                    _ => None,
                })
                .unwrap_or_default()
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = sent().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let after = sent().await;
        assert!(after.1 > before.1, "nothing was sent");
        (after.0 - before.0) as f64 / (after.1 - before.1) as f64
    }

    async fn connected() -> (PeerConnection, PeerConnection) {
        use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};
        use libwebrtc::audio_source::native::NativeAudioSource;
        use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

        let factory = crate::devices::shared_factory();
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
        let answer: String = answer
            .to_string()
            .lines()
            .map(|line| match line.contains("useinbandfec") {
                true => crate::sdp::with_opus_send_quality(line) + "\r\n",
                false => line.to_owned() + "\r\n",
            })
            .collect();
        sender
            .set_remote_description(SessionDescription::parse(&answer, SdpType::Answer).unwrap())
            .await
            .unwrap();
        let (sending, receiving) = (sender.clone(), receiver.clone());
        tokio::spawn(async move {
            let mut state = 0x2545_f491_u32;
            let mut every_frame = tokio::time::interval(Duration::from_millis(10));
            loop {
                every_frame.tick().await;
                while let Ok(candidate) = for_receiver.try_recv() {
                    let _ = receiving.add_ice_candidate(candidate).await;
                }
                while let Ok(candidate) = for_sender.try_recv() {
                    let _ = sending.add_ice_candidate(candidate).await;
                }
                let noise: Vec<i16> = (0..FRAME_SAMPLES)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        ((state as f32 / u32::MAX as f32 - 0.5) * 12_000.) as i16
                    })
                    .collect();
                let _ = source
                    .capture_frame(&AudioFrame {
                        data: noise.into(),
                        sample_rate: SAMPLE_RATE,
                        num_channels: 1,
                        samples_per_channel: FRAME_SAMPLES as u32,
                    })
                    .await;
            }
        });
        for _ in 0..500 {
            if sender.connection_state() == PeerConnectionState::Connected {
                return (sender, receiver);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("not connected");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_encoder_sends_more_and_goes_back() {
        let (sender, receiver) = connected().await;
        let raised = VoiceBitrate {
            raised: true,
            ..Default::default()
        };
        let normal = packet_size(&sender).await;
        assert_eq!(raised.set(&sender).unwrap(), Some(64_000));
        assert_eq!(raised.set(&sender).unwrap(), None, "it has it already");
        let more = packet_size(&sender).await;
        let back = VoiceBitrate::default().set(&sender).unwrap();
        assert_eq!(back, Some(48_000));
        let back = packet_size(&sender).await;
        assert!(more > normal * 1.15, "{more} after {normal}");
        assert!(back < more / 1.15, "{back} after {more}");
        sender.close();
        receiver.close();
    }
}
