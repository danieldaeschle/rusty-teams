use super::followed_streams::InboundVideo;
use super::*;
use crate::diagnostics::AudioCounters;

/// WebRTC gives up about 15 seconds after the first check.
const SLOW_CONNECTION: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub(super) struct StatsSnapshot {
    pub(super) inbound_packets: u64,
    pub(super) inbound_bytes: u64,
    pub(super) outbound_packets: u64,
    pub(super) outbound_bytes: u64,
    pub(super) source_levels: Vec<String>,
    pub(super) video_senders: Vec<String>,
    pub(super) audio_level: f64,
    pub(super) local_level: f64,
    /// `totalAudioEnergy` and `totalSamplesDuration` of each inbound audio stream,
    /// keyed by its stats id.
    pub(super) inbound_energy: Vec<(String, SourceEnergy)>,
    /// `totalAudioEnergy` and `totalSamplesDuration` of each local audio source,
    /// keyed by its stats id.
    pub(super) local_energy: Vec<(String, SourceEnergy)>,
    pub(super) echo_return_loss_enhancement: f64,
    pub(super) video: VideoReport,
    pub(super) inbound_video: Vec<InboundVideo>,
    pub(super) camera_target_bitrate: u64,
    pub(super) share_inbound_packets: u64,
    pub(super) share_outbound_packets: u64,
    pub(super) share_receive: Option<ShareReceive>,
    pub(super) dtls_state: String,
    pub(super) tls_version: String,
    pub(super) dtls_cipher: String,
    pub(super) srtp_cipher: String,
    pub(super) selected_pair: Option<String>,
    pub(super) health: HealthCounters,
    pub(super) transport: TransportDetails,
    /// Packets per inbound audio stream, one entry per SSRC (the values stay out of the report).
    pub(super) inbound_audio_streams: Vec<u64>,
    /// All packets the transport received (RTP, RTCP, DTLS), before any stream demux.
    pub(super) transport_packets_received: u64,
    /// Each inbound video line, cameras and shared screen.
    pub(super) video_decodes: Vec<VideoDecode>,
    pub(super) audio: AudioCounters,
    pub(super) collected: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct VideoDecode {
    pub(super) mid: String,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) frames_decoded: u32,
    /// Seconds, summed over every decoded frame.
    pub(super) total_decode_time: f64,
    pub(super) decoder: String,
    pub(super) packets: u64,
    pub(super) codec: String,
}

/// Per inbound video line over the last interval: the size the mixer sends, the frames decoded
/// and the decode time per frame, next to the widest picture the UI gets from that line.
#[derive(Debug, Default)]
pub(super) struct VideoReceiveLog {
    last: std::collections::HashMap<String, (u32, f64)>,
    last_packets: std::collections::HashMap<String, u64>,
}

impl VideoReceiveLog {
    /// Pictures the user should see that did not come in the last interval: nothing arrives, or
    /// it does not decode. Call it before `line`, which moves on to the next interval.
    pub(super) fn missing(&mut self, asked: &[String], streams: &[VideoDecode]) -> Option<String> {
        if streams.is_empty() {
            return None;
        }
        let before = std::mem::take(&mut self.last_packets);
        self.last_packets = streams
            .iter()
            .map(|stream| (stream.mid.clone(), stream.packets))
            .collect();
        let missing: Vec<String> = asked
            .iter()
            .filter_map(|mid| {
                let Some(stream) = streams.iter().find(|stream| &stream.mid == mid) else {
                    return Some(format!("mid {mid} no packets"));
                };
                let frames = self.last.get(mid).map_or(0, |(frames, _)| *frames);
                if stream.frames_decoded != frames {
                    return None;
                }
                let packets = stream
                    .packets
                    .saturating_sub(before.get(mid).copied().unwrap_or_default());
                Some(match packets {
                    0 => format!("mid {mid} no packets"),
                    packets => format!(
                        "mid {mid} {packets} packets, none decoded, {}",
                        stream.codec
                    ),
                })
            })
            .collect();
        (!missing.is_empty()).then(|| missing.join("; "))
    }

    pub(super) fn line(
        &mut self,
        streams: &[VideoDecode],
        seconds: f64,
        display_width: impl Fn(&str) -> Option<u32>,
    ) -> Option<String> {
        // A failed stats read has no lines at all: keep the numbers for the next one.
        if streams.is_empty() {
            return None;
        }
        let before = std::mem::take(&mut self.last);
        let mut parts = Vec::new();
        for stream in streams {
            self.last.insert(
                stream.mid.clone(),
                (stream.frames_decoded, stream.total_decode_time),
            );
            let (frames_before, time_before) = before
                .get(&stream.mid)
                .copied()
                .filter(|(frames, _)| *frames <= stream.frames_decoded)
                .unwrap_or_default();
            let frames = stream.frames_decoded - frames_before;
            if frames == 0 {
                continue;
            }
            let decode_ms = (stream.total_decode_time - time_before).max(0.) * 1000.;
            parts.push(format!(
                "mid {} {}x{} ui<={} decoded={} ({:.1} fps) decode={:.1} ms/frame {:.0} ms total {}",
                stream.mid,
                stream.width,
                stream.height,
                display_width(&stream.mid).map_or_else(|| "-".to_owned(), |w| w.to_string()),
                frames,
                f64::from(frames) / seconds.max(1.),
                decode_ms / f64::from(frames),
                decode_ms,
                stream.decoder,
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

impl StatsSnapshot {
    /// Tells "nothing arrives" from "packets arrive but no audio stream takes them".
    pub(super) fn audio_receive_summary(&self) -> String {
        format!(
            " audio streams={} {:?} transport in packets={}",
            self.inbound_audio_streams.len(),
            self.inbound_audio_streams,
            self.transport_packets_received
        )
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct SourceEnergy {
    pub(super) energy: f64,
    pub(super) duration: f64,
}

/// The level of one audio stream or source over the interval between two report
/// samples.
///
/// `audioLevel` is the level of the last few milliseconds: in a speech pause it is 0
/// even when the microphone works. `totalAudioEnergy` adds up `audioLevel²` times
/// the duration of every captured frame, so the root of the energy gained divided by
/// the duration gained is the RMS level of the whole interval (WebRTC stats spec,
/// RTCAudioSourceStats). On the same 0..1 scale as `audioLevel`.
#[derive(Debug, Default)]
pub(super) struct IntervalLevel {
    last: Option<SourceEnergy>,
}

impl IntervalLevel {
    /// The RMS level since the last call, or `snapshot` when there is no earlier
    /// reading to compare or the counters did not grow (stats missing, source restarted).
    #[cfg(test)]
    fn level(&mut self, now: Option<SourceEnergy>, snapshot: f64) -> f64 {
        self.rms(now).unwrap_or(snapshot)
    }

    fn rms(&mut self, now: Option<SourceEnergy>) -> Option<f64> {
        let before = std::mem::replace(&mut self.last, now);
        let (before, now) = (before?, now?);
        let energy = now.energy - before.energy;
        let duration = now.duration - before.duration;
        // Written so NaN fails the test too: every comparison with NaN is false.
        let usable = duration > 0.0 && duration.is_finite() && energy >= 0.0 && energy.is_finite();
        if !usable {
            return None;
        }
        Some((energy / duration).sqrt().clamp(0.0, 1.0))
    }
}

/// The send or receive level over the interval between two report samples: the
/// [`IntervalLevel`] of each local audio source or inbound audio stream, the loudest
/// one counts, as `local_level` and `audio_level` of the snapshot take the loudest
/// too. Summing them would let a silent one of the same duration lower the level of
/// the one that carries speech to about 0.71 of it (the root of one half).
#[derive(Debug, Default)]
pub(super) struct StreamLevels {
    streams: std::collections::HashMap<String, IntervalLevel>,
}

impl StreamLevels {
    /// The loudest RMS level since the last call, or `snapshot` when no stream has
    /// a usable interval (first reading, stats missing, counters restarted).
    pub(super) fn level(&mut self, now: &[(String, SourceEnergy)], snapshot: f64) -> f64 {
        self.streams
            .retain(|id, _| now.iter().any(|(stream, _)| stream == id));
        now.iter()
            .filter_map(|(id, energy)| {
                self.streams
                    .entry(id.clone())
                    .or_default()
                    .rms(Some(*energy))
            })
            .reduce(f64::max)
            .unwrap_or(snapshot)
    }
}

#[derive(Debug, Default)]
pub(super) struct ShareReceive {
    pub(super) frames_decoded: u32,
    pub(super) key_frames_decoded: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) frames_per_second: f64,
    pub(super) pli_count: u32,
    pub(super) fir_count: u32,
    pub(super) freeze_count: u32,
    pub(super) qp_sum: u64,
    pub(super) bytes_received: u64,
}

impl ShareReceive {
    pub(super) fn average_qp(&self) -> u64 {
        self.qp_sum
            .checked_div(u64::from(self.frames_decoded))
            .unwrap_or(0)
    }

    pub(super) fn summary(&self) -> String {
        format!(
            " share in decoded={} keyframes={} {}x{} fps={:.0} qp={} bytes={} pli={} fir={} freezes={}",
            self.frames_decoded,
            self.key_frames_decoded,
            self.width,
            self.height,
            self.frames_per_second,
            self.average_qp(),
            self.bytes_received,
            self.pli_count,
            self.fir_count,
            self.freeze_count
        )
    }
}

pub(super) async fn collect_stats(peer: &PeerConnection, share_mids: &[String]) -> StatsSnapshot {
    let Ok(stats) = peer.get_stats().await else {
        return StatsSnapshot::default();
    };
    let mut snapshot = StatsSnapshot {
        collected: true,
        ..StatsSnapshot::default()
    };
    (snapshot.health, snapshot.transport) = health_from_stats(&stats);
    let mut selected_pair_id = None;
    for entry in &stats {
        match entry {
            RtcStats::InboundRtp(inbound) if inbound.stream.kind == "audio" => {
                snapshot.inbound_packets += inbound.received.packets_received;
                snapshot
                    .inbound_audio_streams
                    .push(inbound.received.packets_received);
                snapshot.inbound_bytes += inbound.inbound.bytes_received;
                let audio = &mut snapshot.audio;
                audio.in_bytes += inbound.inbound.bytes_received;
                audio.in_lost += inbound.received.packets_lost.max(0) as u64;
                audio.in_samples += inbound.inbound.total_samples_received;
                audio.in_concealed_samples += inbound
                    .inbound
                    .concealed_samples
                    .saturating_sub(inbound.inbound.silent_concealed_samples);
                audio.in_fec_packets += inbound.inbound.fec_packets_received;
                if audio.in_codec.is_empty() {
                    audio.in_codec = codec_text(&stats, &inbound.stream.codec_id);
                }
                snapshot.audio_level = snapshot.audio_level.max(inbound.inbound.audio_level);
                snapshot.inbound_energy.push((
                    inbound.rtc.id.clone(),
                    SourceEnergy {
                        energy: inbound.inbound.total_audio_energy,
                        duration: inbound.inbound.total_samples_duration,
                    },
                ));
            }
            RtcStats::MediaSource(source) if source.source.kind == "audio" => {
                snapshot.local_level = snapshot.local_level.max(source.audio.audio_level);
                snapshot.local_energy.push((
                    source.rtc.id.clone(),
                    SourceEnergy {
                        energy: source.audio.total_audio_energy,
                        duration: source.audio.total_samples_duration,
                    },
                ));
                snapshot.source_levels.push(format!(
                    "{}={:.3}",
                    source.source.track_identifier, source.audio.audio_level
                ));
                snapshot.echo_return_loss_enhancement = source.audio.echo_return_loss_enhancement;
            }
            RtcStats::OutboundRtp(outbound) if outbound.stream.kind == "audio" => {
                snapshot.outbound_packets += outbound.sent.packets_sent;
                snapshot.outbound_bytes += outbound.sent.bytes_sent;
                snapshot.audio.out_bytes += outbound.sent.bytes_sent;
                if snapshot.audio.out_codec.is_empty() {
                    snapshot.audio.out_codec = codec_text(&stats, &outbound.stream.codec_id);
                }
            }
            RtcStats::InboundRtp(inbound) if inbound.stream.kind == "video" => {
                snapshot.video.inbound_packets += inbound.received.packets_received;
                snapshot.inbound_video.push(InboundVideo {
                    mid: inbound.inbound.mid.clone(),
                    ssrc: inbound.stream.ssrc,
                    last_packet_ms: inbound.inbound.last_packet_received_timestamp,
                    frames_decoded: inbound.inbound.frames_decoded,
                });
                if share_mids.contains(&inbound.inbound.mid) {
                    snapshot.share_inbound_packets += inbound.received.packets_received;
                    snapshot.share_receive = Some(ShareReceive {
                        frames_decoded: inbound.inbound.frames_decoded,
                        key_frames_decoded: inbound.inbound.key_frames_decoded,
                        width: inbound.inbound.frame_width,
                        height: inbound.inbound.frame_height,
                        frames_per_second: inbound.inbound.frames_per_second,
                        pli_count: inbound.inbound.pli_count,
                        fir_count: inbound.inbound.fir_count,
                        freeze_count: inbound.inbound.freeze_count,
                        qp_sum: inbound.inbound.qp_sum,
                        bytes_received: inbound.inbound.bytes_received,
                    });
                }
                snapshot.video_decodes.push(VideoDecode {
                    mid: inbound.inbound.mid.clone(),
                    width: inbound.inbound.frame_width,
                    height: inbound.inbound.frame_height,
                    frames_decoded: inbound.inbound.frames_decoded,
                    total_decode_time: inbound.inbound.total_decode_time,
                    decoder: inbound.inbound.decoder_implementation.clone(),
                    packets: inbound.received.packets_received,
                    codec: codec_text(&stats, &inbound.stream.codec_id),
                });
                snapshot.video.inbound_frames_decoded += u64::from(inbound.inbound.frames_decoded);
                snapshot.video.inbound_width = snapshot
                    .video
                    .inbound_width
                    .max(inbound.inbound.frame_width);
                snapshot.video.inbound_height = snapshot
                    .video
                    .inbound_height
                    .max(inbound.inbound.frame_height);
            }
            RtcStats::RemoteInboundRtp(remote) if remote.stream.kind == "video" => {
                snapshot.video.remote_reports += remote.remote_inbound.round_trip_time_measurements;
                snapshot.video.remote_round_trip_ms = snapshot
                    .video
                    .remote_round_trip_ms
                    .max(remote.remote_inbound.round_trip_time * 1000.0);
            }
            RtcStats::OutboundRtp(outbound) if outbound.stream.kind == "video" => {
                snapshot.video.outbound_packets += outbound.sent.packets_sent;
                if share_mids.contains(&outbound.outbound.mid) {
                    snapshot.share_outbound_packets += outbound.sent.packets_sent;
                } else if outbound.outbound.active {
                    snapshot.camera_target_bitrate = snapshot
                        .camera_target_bitrate
                        .max(outbound.outbound.target_bitrate as u64);
                }
                snapshot.video.outbound_frames_encoded +=
                    u64::from(outbound.outbound.frames_encoded);
                snapshot.video_senders.push(format!(
                    "mid {} packets={} key={} pli={} fir={} nack={} target={:.0}kbps limit={:?} active={}",
                    outbound.outbound.mid,
                    outbound.sent.packets_sent,
                    outbound.outbound.key_frames_encoded,
                    outbound.outbound.pli_count,
                    outbound.outbound.fir_count,
                    outbound.outbound.nack_count,
                    outbound.outbound.target_bitrate / 1000.0,
                    outbound.outbound.quality_limitation_reason,
                    outbound.outbound.active
                ));
                snapshot.video.outbound_width = snapshot
                    .video
                    .outbound_width
                    .max(outbound.outbound.frame_width);
                snapshot.video.outbound_height = snapshot
                    .video
                    .outbound_height
                    .max(outbound.outbound.frame_height);
            }
            RtcStats::Transport(transport) => {
                snapshot.transport_packets_received += transport.transport.packets_received;
                snapshot.dtls_state = format!("{:?}", transport.transport.dtls_state);
                snapshot.tls_version = transport.transport.tls_version.clone();
                snapshot.dtls_cipher = transport.transport.dtls_cipher.clone();
                snapshot.srtp_cipher = transport.transport.srtp_cipher.clone();
                if !transport.transport.selected_candidate_pair_id.is_empty() {
                    selected_pair_id = Some(transport.transport.selected_candidate_pair_id.clone());
                }
            }
            _ => {}
        }
    }
    if let Some(pair_id) = selected_pair_id {
        let pair = stats.iter().find_map(|entry| match entry {
            RtcStats::CandidatePair(pair) if pair.rtc.id == pair_id => Some(pair),
            _ => None,
        });
        if let Some(pair) = pair {
            snapshot.selected_pair = Some(format!(
                "local {} <-> remote {}",
                candidate_text(&stats, &pair.candidate_pair.local_candidate_id),
                candidate_text(&stats, &pair.candidate_pair.remote_candidate_id)
            ));
        }
    }
    snapshot
}

/// Like "Relay/udp via Tls", without addresses.
fn candidate_text(stats: &[RtcStats], candidate_id: &str) -> String {
    stats
        .iter()
        .find_map(|entry| match entry {
            RtcStats::LocalCandidate(local) if local.rtc.id == candidate_id => {
                Some(&local.local_candidate)
            }
            RtcStats::RemoteCandidate(remote) if remote.rtc.id == candidate_id => {
                Some(&remote.remote_candidate)
            }
            _ => None,
        })
        .map(|candidate| {
            let kind = candidate
                .candidate_type
                .map(|kind| format!("{kind:?}"))
                .unwrap_or_default();
            let relay = candidate
                .relay_protocol
                .map(|relay| format!(" via {relay:?}"))
                .unwrap_or_default();
            format!("{kind}/{}{relay}", candidate.protocol)
        })
        .unwrap_or_else(|| "?".into())
}

/// The own ways to connect and what became of each pair with one of the other side.
fn connection_paths(stats: &[RtcStats]) -> String {
    let mut own = std::collections::BTreeMap::<String, usize>::new();
    let mut pairs = Vec::new();
    for entry in stats {
        match entry {
            RtcStats::LocalCandidate(local) => {
                *own.entry(candidate_text(stats, &local.rtc.id)).or_default() += 1;
            }
            RtcStats::CandidatePair(pair) => {
                let pair = &pair.candidate_pair;
                let state = pair
                    .state
                    .map_or_else(|| "?".to_owned(), |state| format!("{state:?}"));
                pairs.push(format!(
                    "{} <-> {}: {state}, {} of {} checks answered",
                    candidate_text(stats, &pair.local_candidate_id),
                    candidate_text(stats, &pair.remote_candidate_id),
                    pair.responses_received,
                    pair.requests_sent,
                ));
            }
            _ => {}
        }
    }
    let own: Vec<String> = own
        .into_iter()
        .map(|(kind, count)| format!("{count}x {kind}"))
        .collect();
    let list = |items: Vec<String>, separator: &str| match items.is_empty() {
        true => "none".to_owned(),
        false => items.join(separator),
    };
    format!("own: {}; pairs: {}", list(own, ", "), list(pairs, "; "))
}

/// Notes the paths of a call that does not connect, before WebRTC gives up and forgets them.
pub(super) fn record_slow_connection(peer: PeerConnection, timeline: Timeline) {
    tokio::spawn(async move {
        tokio::time::sleep(SLOW_CONNECTION).await;
        if peer.connection_state() == PeerConnectionState::Connecting
            && let Ok(stats) = peer.get_stats().await
        {
            timeline.record("still connecting", connection_paths(&stats));
        }
    });
}

fn codec_text(stats: &[RtcStats], codec_id: &str) -> String {
    stats
        .iter()
        .find_map(|entry| match entry {
            RtcStats::Codec(codec) if !codec_id.is_empty() && codec.rtc.id == codec_id => Some(
                format!(
                    "{} {} {}",
                    codec.codec.mime_type, codec.codec.payload_type, codec.codec.sdp_fmtp_line
                )
                .trim_end()
                .to_owned(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{
        IntervalLevel, SourceEnergy, StatsSnapshot, StreamLevels, VideoDecode, VideoReceiveLog,
    };

    fn reading(energy: f64, duration: f64) -> Option<SourceEnergy> {
        Some(SourceEnergy { energy, duration })
    }

    #[test]
    fn the_level_covers_the_whole_interval_not_the_last_moment() {
        let mut level = IntervalLevel::default();
        assert_eq!(level.level(reading(0.0, 0.0), 0.0), 0.0);
        // Two seconds: one at level 0.2, one silent. The moment of the sample is silent.
        let rms = level.level(reading(0.2 * 0.2, 2.0), 0.0);
        assert!((rms - (0.02_f64).sqrt()).abs() < 1e-9, "{rms}");
        assert!(rms > 0.1);
    }

    #[test]
    fn a_silent_interval_reads_zero() {
        let mut level = IntervalLevel::default();
        level.level(reading(0.5, 10.0), 0.3);
        assert_eq!(level.level(reading(0.5, 12.0), 0.3), 0.0);
    }

    #[test]
    fn without_a_usable_interval_the_snapshot_stays() {
        let mut level = IntervalLevel::default();
        assert_eq!(level.level(reading(1.0, 4.0), 0.25), 0.25, "first reading");
        assert_eq!(level.level(None, 0.5), 0.5, "stats missing");
        assert_eq!(level.level(reading(1.0, 4.0), 0.125), 0.125, "after a gap");
        assert_eq!(
            level.level(reading(1.0, 4.0), 0.0625),
            0.0625,
            "no time passed"
        );
        assert_eq!(
            level.level(reading(0.1, 6.0), 0.75),
            0.75,
            "counters restarted"
        );
        let rms = level.level(reading(0.1 + 2.0 * 0.09, 8.0), 0.0);
        assert!((rms - 0.3).abs() < 1e-9, "{rms}");
    }

    #[test]
    fn counters_that_are_not_numbers_keep_the_snapshot() {
        let mut level = IntervalLevel::default();
        level.level(reading(0.0, 0.0), 0.0);
        assert_eq!(level.level(reading(0.5, f64::NAN), 0.25), 0.25, "duration");
        let mut level = IntervalLevel::default();
        level.level(reading(0.0, 0.0), 0.0);
        assert_eq!(level.level(reading(f64::NAN, 2.0), 0.25), 0.25, "energy");
        let mut level = IntervalLevel::default();
        level.level(reading(0.0, 0.0), 0.0);
        assert_eq!(
            level.level(reading(0.5, f64::INFINITY), 0.25),
            0.25,
            "endless duration"
        );
    }

    fn streams(readings: &[(&str, f64, f64)]) -> Vec<(String, SourceEnergy)> {
        readings
            .iter()
            .map(|&(id, energy, duration)| (id.to_owned(), SourceEnergy { energy, duration }))
            .collect()
    }

    #[test]
    fn the_receive_level_is_the_loudest_stream_over_the_interval() {
        let mut level = StreamLevels::default();
        let first = streams(&[("a", 0.0, 0.0), ("b", 0.0, 0.0)]);
        assert_eq!(level.level(&first, 0.0), 0.0);
        // Stream a spoke at 0.2 for one of two seconds, b stayed silent; the moment is silent.
        let rms = level.level(&streams(&[("a", 0.2 * 0.2, 2.0), ("b", 0.0, 2.0)]), 0.0);
        assert!((rms - (0.02_f64).sqrt()).abs() < 1e-9, "{rms}");
    }

    #[test]
    fn a_silent_second_source_does_not_lower_the_send_level() {
        let mut level = StreamLevels::default();
        level.level(&streams(&[("mic", 0.0, 0.0), ("idle", 0.0, 0.0)]), 0.0);
        let rms = level.level(
            &streams(&[("mic", 0.3 * 0.3 * 2.0, 2.0), ("idle", 0.0, 2.0)]),
            0.0,
        );
        assert!((rms - 0.3).abs() < 1e-9, "{rms}");
    }

    #[test]
    fn without_a_usable_receive_interval_the_snapshot_stays() {
        let mut level = StreamLevels::default();
        assert_eq!(
            level.level(&streams(&[("a", 1.0, 4.0)]), 0.25),
            0.25,
            "first"
        );
        assert_eq!(level.level(&[], 0.5), 0.5, "no inbound audio");
        assert_eq!(
            level.level(&streams(&[("a", 1.0, 4.0)]), 0.125),
            0.125,
            "after a gap"
        );
        assert_eq!(
            level.level(&streams(&[("a", 1.0, 4.0)]), 0.0625),
            0.0625,
            "no time passed"
        );
        assert_eq!(
            level.level(&streams(&[("a", 0.1, 6.0)]), 0.75),
            0.75,
            "restarted"
        );
        // A new stream has no earlier reading; the one with an interval counts.
        let rms = level.level(
            &streams(&[("a", 0.1 + 2.0 * 0.09, 8.0), ("c", 5.0, 1.0)]),
            0.0,
        );
        assert!((rms - 0.3).abs() < 1e-9, "{rms}");
    }

    fn inbound(mid: &str, width: u32, frames: u32, decode_seconds: f64) -> VideoDecode {
        VideoDecode {
            mid: mid.into(),
            width,
            height: width * 9 / 16,
            frames_decoded: frames,
            total_decode_time: decode_seconds,
            decoder: "FFmpeg".into(),
            packets: u64::from(frames) * 2,
            codec: "video/H264 107".into(),
        }
    }

    #[test]
    fn a_picture_that_does_not_show_says_whether_it_arrives() {
        let mut log = VideoReceiveLog::default();
        let asked = ["2".to_owned(), "3".to_owned(), "4".to_owned()];
        let undecodable = VideoDecode {
            packets: 120,
            ..inbound("3", 0, 0, 0.)
        };
        let streams = [inbound("2", 640, 300, 1.5), undecodable.clone()];
        assert_eq!(
            log.missing(&asked, &streams).unwrap(),
            "mid 3 120 packets, none decoded, video/H264 107; mid 4 no packets"
        );
        log.line(&streams, 30., |_| None);
        assert_eq!(
            log.missing(&asked[..2], &streams).unwrap(),
            "mid 2 no packets; mid 3 no packets",
            "both stalled in the second interval"
        );
        assert_eq!(log.missing(&asked, &[]), None, "a failed read");
        assert_eq!(
            log.missing(&asked[..1], &[inbound("2", 640, 600, 3.)]),
            None
        );
    }

    #[test]
    fn the_video_receive_line_shows_each_stream_over_the_interval() {
        let mut log = VideoReceiveLog::default();
        let width = |mid: &str| (mid == "2").then_some(640);
        let first = log
            .line(&[inbound("2", 640, 300, 1.5)], 30., width)
            .expect("a first line");
        assert!(
            first.contains("mid 2 640x360 ui<=640 decoded=300 (10.0 fps)"),
            "{first}"
        );
        assert!(first.contains("decode=5.0 ms/frame"), "{first}");
        let second = log
            .line(
                &[inbound("2", 640, 1200, 3.3), inbound("3", 1280, 60, 0.6)],
                30.,
                width,
            )
            .expect("a second line");
        assert!(
            second.contains(
                "mid 2 640x360 ui<=640 decoded=900 (30.0 fps) decode=2.0 ms/frame 1800 ms total"
            ),
            "{second}"
        );
        assert!(
            second.contains("mid 3 1280x720 ui<=- decoded=60"),
            "{second}"
        );
    }

    #[test]
    fn a_stalled_or_restarted_stream_is_left_out_or_counted_afresh() {
        let mut log = VideoReceiveLog::default();
        let none = |_: &str| None;
        log.line(&[inbound("2", 640, 300, 1.)], 30., none);
        assert_eq!(log.line(&[inbound("2", 640, 300, 1.)], 30., none), None);
        assert_eq!(log.line(&[], 30., none), None, "a failed read");
        assert_eq!(log.line(&[inbound("2", 640, 300, 1.)], 30., none), None);
        let restarted = log
            .line(&[inbound("2", 640, 30, 0.1)], 30., none)
            .expect("a restarted stream");
        assert!(restarted.contains("decoded=30 "), "{restarted}");
    }

    #[test]
    fn the_audio_receive_summary_counts_streams_and_transport_packets() {
        let snapshot = StatsSnapshot {
            inbound_audio_streams: vec![15038, 12],
            transport_packets_received: 60511,
            ..StatsSnapshot::default()
        };
        assert_eq!(
            snapshot.audio_receive_summary(),
            " audio streams=2 [15038, 12] transport in packets=60511"
        );
        assert_eq!(
            StatsSnapshot::default().audio_receive_summary(),
            " audio streams=0 [] transport in packets=0"
        );
    }

    #[test]
    fn a_call_that_does_not_connect_names_its_paths_without_addresses() {
        use super::{RtcStats, connection_paths};
        let stats: Vec<RtcStats> = serde_json::from_value(serde_json::json!([
            {"type": "local-candidate", "id": "L1", "timestamp": 0, "candidateType": "host",
             "protocol": "udp", "address": "192.0.2.7"},
            {"type": "local-candidate", "id": "L2", "timestamp": 0, "candidateType": "relay",
             "protocol": "udp", "relayProtocol": "tcp", "address": "198.51.100.9"},
            {"type": "remote-candidate", "id": "R1", "timestamp": 0, "candidateType": "relay",
             "protocol": "udp", "address": "203.0.113.5"},
            {"type": "candidate-pair", "id": "P1", "timestamp": 0, "localCandidateId": "L2",
             "remoteCandidateId": "R1", "state": "in-progress", "requestsSent": 7,
             "responsesReceived": 0}
        ]))
        .unwrap();
        let text = connection_paths(&stats);
        assert_eq!(
            text,
            "own: 1x Host/udp, 1x Relay/udp via Tcp; pairs: \
             Relay/udp via Tcp <-> Relay/udp: InProgress, 0 of 7 checks answered"
        );
        assert_eq!(connection_paths(&[]), "own: none; pairs: none");
    }
}
