use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use libwebrtc::MediaType;
use libwebrtc::peer_connection::PeerConnection;
use libwebrtc::peer_connection_factory::PeerConnectionFactory;
use libwebrtc::rtp_parameters::{RtpCodecCapability, RtpEncodingParameters};
use libwebrtc::rtp_transceiver::{RtpTransceiver, RtpTransceiverDirection, RtpTransceiverInit};
use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::sdp::{LineRole, OfferPlan, StreamLine};
use crate::send_control::capture_macroblocks;
use crate::video_frame::{PERSON_MAX_WIDTH, VideoKey};
use crate::video_quality::VideoQuality;

pub const RECEIVE_SLOTS: usize = 9;
pub const CAMERA_MID: &str = "1";
pub const SHARE_MID: &str = "11";
pub const ONE_TO_ONE_SHARE_MID: &str = "2";

const CAMERA_LINE_LABEL: &str = "main-video";
const SHARE_LINE_LABEL: &str = "applicationsharing-video";
const CAMERA_STREAM: &str = "camera";
pub const SCREEN_STREAM: &str = "screen";
const H264: &str = "video/h264";
const RTX: &str = "video/rtx";
const NO_SOURCE: i64 = -1;
const STAGE_720_REQUEST: ReceiveLimits = ReceiveLimits {
    max_fs: 3600,
    max_fps: 3000,
    max_mbps: 108_000,
};
/// 1080p @ 30: max-fs 8160 macroblocks, mbps ≈ 8160 * 30.
const STAGE_1080_REQUEST: ReceiveLimits = ReceiveLimits {
    max_fs: 8160,
    max_fps: 3000,
    max_mbps: 244_800,
};
const SMALL_REQUEST: ReceiveLimits = ReceiveLimits {
    max_fs: 920,
    max_fps: 3000,
    max_mbps: 27_600,
};
const SCREEN_REQUEST: ReceiveLimits = ReceiveLimits {
    max_fs: 8160,
    max_fps: 1500,
    max_mbps: 135_000,
};
const SUBSCRIBE_PROFILE: &str = "64001f";
const SIMULCAST_RIDS: [&str; 3] = ["1", "2", "3"];
const SIMULCAST_START_SCALES: [f64; 3] = [4.0, 2.0, 1.0];
const SIMULCAST_SCALABILITY: &str = "L1T1";
const THREE_LAYER_MIN_FS: u32 = 2040;
const SEND_CAPABILITY_FPS: u32 = 30;

/// How much picture a tile asks the mixer for: about 360p, 720p, or 1080p (1080p only with the
/// 1080p quality setting, see [`TileDetail::capped`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TileDetail {
    #[default]
    Stage,
    Medium,
    Small,
}

/// A tile may show a picture up to this much smaller than itself before it asks for the next size.
const UPSCALE_ALLOWED: f32 = 4. / 3.;
/// A tile keeps its size until it shrinks this far below the step it went up at, so resizing
/// the window around a step does not re-send the request each time.
const STEP_DOWN_BELOW: f32 = 0.85;
const SMALL_WIDTH: u32 = 640;
const MEDIUM_WIDTH: u32 = 1280;
const STAGE_1080_WIDTH: u32 = 1920;

impl TileDetail {
    fn rank(self) -> u8 {
        match self {
            TileDetail::Small => 0,
            TileDetail::Medium => 1,
            TileDetail::Stage => 2,
        }
    }

    fn one_down(self) -> Self {
        match self {
            TileDetail::Stage => TileDetail::Medium,
            TileDetail::Medium | TileDetail::Small => TileDetail::Small,
        }
    }

    /// Width the picture must have before this size is asked for.
    fn step_up_at(self) -> f32 {
        match self {
            TileDetail::Small => 0.,
            TileDetail::Medium => SMALL_WIDTH as f32,
            TileDetail::Stage => MEDIUM_WIDTH as f32,
        }
    }

    /// The smallest request that fills a 16:9 tile `physical_width` device pixels wide. A tile that
    /// had a larger request (`previous`) keeps it until it is clearly smaller.
    pub fn for_width(physical_width: f32, previous: Option<TileDetail>) -> Self {
        let needed = physical_width / UPSCALE_ALLOWED;
        let fresh = if needed <= SMALL_WIDTH as f32 {
            TileDetail::Small
        } else if needed <= MEDIUM_WIDTH as f32 {
            TileDetail::Medium
        } else {
            TileDetail::Stage
        };
        let Some(mut held) = previous.filter(|held| held.rank() > fresh.rank()) else {
            return fresh;
        };
        while held.rank() > fresh.rank() && needed <= held.step_up_at() * STEP_DOWN_BELOW {
            held = held.one_down();
        }
        held
    }

    /// 1080p only when the user chose it; otherwise a large tile gets 720p. With the 1080p
    /// picture the UI would convert more pixels than before for the same decode.
    pub fn capped(self, quality: VideoQuality) -> Self {
        match (self, quality) {
            (TileDetail::Stage, VideoQuality::Auto | VideoQuality::P720) => TileDetail::Medium,
            (detail, _) => detail,
        }
    }

    fn limits(self) -> ReceiveLimits {
        match self {
            TileDetail::Stage => STAGE_1080_REQUEST,
            TileDetail::Medium => STAGE_720_REQUEST,
            TileDetail::Small => SMALL_REQUEST,
        }
    }

    /// Widest picture this request can carry.
    fn picture_width(self) -> u32 {
        match self {
            TileDetail::Stage => STAGE_1080_WIDTH,
            TileDetail::Medium => MEDIUM_WIDTH,
            TileDetail::Small => SMALL_WIDTH,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoWant {
    pub mri: String,
    pub detail: TileDetail,
    /// Drawn width of the tile in device pixels; 0 when unknown.
    pub width: u32,
}

impl VideoWant {
    /// Widest picture the UI gets for this tile: never wider than drawn nor than the request.
    /// Unknown tiles keep the old 640 px.
    pub fn ui_width(&self, quality: VideoQuality) -> u32 {
        if self.width == 0 {
            return PERSON_MAX_WIDTH;
        }
        let request = self.detail.capped(quality).picture_width();
        self.width.min(request).max(2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReceiveLimits {
    max_fs: u32,
    max_fps: u32,
    max_mbps: u32,
}

pub fn offer_plan() -> OfferPlan {
    OfferPlan {
        screen_share_mids: vec![SHARE_MID.to_owned()],
        gallery_mids: Vec::new(),
        fold_groups: Vec::new(),
    }
}

pub fn one_to_one_plan() -> OfferPlan {
    OfferPlan::default()
}

/// Offered after the audio line: camera, `RECEIVE_SLOTS` receive-only slots, screen share (mids 1, 2-10, 11).
#[derive(Clone)]
pub struct VideoLines {
    pub camera: RtpTransceiver,
    pub share: Option<RtpTransceiver>,
}

fn h264_only(capabilities: Vec<RtpCodecCapability>) -> Vec<RtpCodecCapability> {
    capabilities
        .into_iter()
        .filter(|codec| {
            let mime = codec.mime_type.to_ascii_lowercase();
            mime == H264 || mime == RTX
        })
        .collect()
}

fn add_line(
    peer: &PeerConnection,
    direction: RtpTransceiverDirection,
    stream: Option<&str>,
    codecs: Vec<RtpCodecCapability>,
    send_encodings: Vec<RtpEncodingParameters>,
) -> Result<RtpTransceiver> {
    let init = RtpTransceiverInit {
        direction,
        stream_ids: stream.map(str::to_owned).into_iter().collect(),
        send_encodings,
    };
    let transceiver = peer
        .add_transceiver_for_media(MediaType::Video, init)
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    transceiver
        .set_codec_preferences(codecs)
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    Ok(transceiver)
}

fn simulcast_encodings() -> Vec<RtpEncodingParameters> {
    SIMULCAST_RIDS
        .iter()
        .zip(SIMULCAST_START_SCALES)
        .map(|(rid, scale)| RtpEncodingParameters {
            rid: (*rid).to_owned(),
            scale_resolution_down_by: Some(scale),
            scalability_mode: Some(SIMULCAST_SCALABILITY.to_owned()),
            ..RtpEncodingParameters::default()
        })
        .collect()
}

pub fn add_video_lines(
    peer: &PeerConnection,
    factory: &PeerConnectionFactory,
) -> Result<VideoLines> {
    let sending = h264_only(factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
    let receiving = h264_only(
        factory
            .get_rtp_receiver_capabilities(MediaType::Video)
            .codecs,
    );
    let camera = add_line(
        peer,
        RtpTransceiverDirection::SendRecv,
        Some(CAMERA_STREAM),
        sending.clone(),
        simulcast_encodings(),
    )?;
    for _ in 0..RECEIVE_SLOTS {
        add_line(
            peer,
            RtpTransceiverDirection::RecvOnly,
            None,
            receiving.clone(),
            Vec::new(),
        )?;
    }
    let share = add_line(
        peer,
        RtpTransceiverDirection::SendRecv,
        Some(SCREEN_STREAM),
        sending,
        Vec::new(),
    )?;
    Ok(VideoLines {
        camera,
        share: Some(share),
    })
}

/// Restricts an adopted direct share transceiver to H.264 + RTX, matching `add_share_line`.
pub fn prefer_h264_share_codecs(
    transceiver: &RtpTransceiver,
    factory: &PeerConnectionFactory,
) -> Result<()> {
    let codecs = h264_only(factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
    if codecs.is_empty() {
        return Ok(());
    }
    transceiver
        .set_codec_preferences(codecs)
        .map_err(|error| Error::Webrtc(error.to_string()))
}

/// A sharing line added to a running direct call, the way Teams adds it before its share offer.
pub fn add_share_line(
    peer: &PeerConnection,
    factory: &PeerConnectionFactory,
) -> Result<RtpTransceiver> {
    let sending = h264_only(factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
    add_line(
        peer,
        RtpTransceiverDirection::SendRecv,
        Some(SCREEN_STREAM),
        sending,
        Vec::new(),
    )
}

/// Teams desktop offers only audio and main-video on initial 1:1 invites and adds
/// `applicationsharing-video` on demand; pre-creating it inactive causes Teams
/// desktop to answer with a low `max-mbps`/`max-fps` cap that breaks later shares.
pub fn add_one_to_one_lines(
    peer: &PeerConnection,
    factory: &PeerConnectionFactory,
) -> Result<VideoLines> {
    let sending = h264_only(factory.get_rtp_sender_capabilities(MediaType::Video).codecs);
    let camera = add_line(
        peer,
        RtpTransceiverDirection::SendRecv,
        Some(CAMERA_STREAM),
        sending,
        Vec::new(),
    )?;
    Ok(VideoLines {
        camera,
        share: None,
    })
}

/// Per-line direction told to the mixer through `updateMediaDescriptions`; no SDP renegotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaDescription {
    pub mid: String,
    pub direction: &'static str,
    pub label: Option<&'static str>,
    pub replacement_scope: Option<&'static str>,
}

impl MediaDescription {
    pub fn camera(sending: bool) -> Self {
        Self::camera_line(CAMERA_MID, sending)
    }

    pub fn share(sending: bool) -> Self {
        Self::share_line(SHARE_MID, sending)
    }

    pub fn camera_line(mid: impl Into<String>, sending: bool) -> Self {
        Self::line(mid.into(), sending, "sendrecv", CAMERA_LINE_LABEL)
    }

    /// Teams single-stream screen sharing sends `sendonly` (matching TsCalling's
    /// `calculateSharingDirection`); `sendrecv` is reserved for multi-VBSS clients.
    pub fn share_line(mid: impl Into<String>, sending: bool) -> Self {
        Self::line(mid.into(), sending, "sendonly", SHARE_LINE_LABEL)
    }

    /// Tells the mixer to replace any active presentation when starting a share.
    pub fn with_replacement(mut self) -> Self {
        if self.direction != "recvonly" {
            self.replacement_scope = Some("all");
        }
        self
    }

    fn line(mid: String, sending: bool, send_direction: &'static str, label: &'static str) -> Self {
        if sending {
            MediaDescription {
                mid,
                direction: send_direction,
                label: Some(label),
                replacement_scope: None,
            }
        } else {
            MediaDescription {
                mid,
                direction: "recvonly",
                label: None,
                replacement_scope: None,
            }
        }
    }

    pub fn wire(&self) -> Value {
        let mut description = json!({"mid": self.mid, "direction": self.direction});
        if let Some(label) = self.label {
            description["label"] = json!(label);
        }
        if let Some(scope) = self.replacement_scope {
            description["replacementContext"] = json!({"scope": scope});
        }
        description
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiveSlot {
    pub mid: String,
    pub stream_id: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotTable {
    pub people: Vec<ReceiveSlot>,
    pub screen: Option<ReceiveSlot>,
}

impl SlotTable {
    pub fn from_streams(streams: &[StreamLine]) -> Self {
        let slot = |stream: &StreamLine| {
            Some(ReceiveSlot {
                mid: stream.browser_mid.clone(),
                stream_id: stream.source_stream_id?,
            })
        };
        let people = streams
            .iter()
            .filter(|stream| stream.role == LineRole::MainVideo)
            .skip(1)
            .filter_map(slot)
            .take(RECEIVE_SLOTS)
            .collect();
        // A folded `applicationsharing-video` line expands to several browser mids; only the last
        // one carries `x-source-streamid`. Taking the first dropped the whole share slot.
        let screen = streams
            .iter()
            .filter(|stream| stream.role == LineRole::ScreenShare)
            .filter_map(slot)
            .next_back();
        SlotTable { people, screen }
    }

    pub fn is_empty(&self) -> bool {
        self.people.is_empty() && self.screen.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub mri: String,
    pub source: u32,
    pub detail: TileDetail,
}

impl Assignment {
    fn same_source(&self, other: &Assignment) -> bool {
        self.mri == other.mri && self.source == other.source
    }
}

pub fn plan_receive(
    current: &[Option<Assignment>],
    candidates: &[Assignment],
) -> Vec<Option<Assignment>> {
    let wanted: Vec<&Assignment> = candidates.iter().take(current.len()).collect();
    let mut next: Vec<Option<Assignment>> = current
        .iter()
        .map(|slot| {
            let held = slot.as_ref()?;
            wanted
                .iter()
                .find(|assignment| assignment.same_source(held))
                .map(|assignment| (*assignment).clone())
        })
        .collect();
    for assignment in wanted {
        if next
            .iter()
            .flatten()
            .any(|held| held.same_source(assignment))
        {
            continue;
        }
        if let Some(free) = next.iter_mut().find(|slot| slot.is_none()) {
            *free = Some(assignment.clone());
        }
    }
    next
}

pub fn prioritize(
    candidates: Vec<(String, u32)>,
    speaker_history: &[String],
    wants: Option<&[VideoWant]>,
) -> Vec<Assignment> {
    if let Some(wants) = wants {
        return wants
            .iter()
            .filter_map(|want| {
                let (mri, source) = candidates.iter().find(|(mri, _)| *mri == want.mri)?;
                Some(Assignment {
                    mri: mri.clone(),
                    source: *source,
                    detail: want.detail,
                })
            })
            .collect();
    }
    let rank = |mri: &str| {
        speaker_history
            .iter()
            .position(|speaker| speaker == mri)
            .unwrap_or(usize::MAX)
    };
    let mut ordered: Vec<Assignment> = candidates
        .into_iter()
        .map(|(mri, source)| Assignment {
            mri,
            source,
            detail: TileDetail::Stage,
        })
        .collect();
    ordered.sort_by_key(|assignment| rank(&assignment.mri));
    ordered
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRequest {
    pub mid: String,
    pub stream_id: u32,
    pub source: Option<u32>,
    pub screen: bool,
    pub detail: TileDetail,
    pub quality: VideoQuality,
}

pub fn requests_for(
    current: &[Option<Assignment>],
    next: &[Option<Assignment>],
    slots: &[ReceiveSlot],
    quality: VideoQuality,
) -> Vec<SourceRequest> {
    slots
        .iter()
        .zip(current.iter().zip(next))
        .filter(|(_, (before, after))| before != after)
        .map(|(slot, (_, after))| SourceRequest {
            mid: slot.mid.clone(),
            stream_id: slot.stream_id,
            source: after.as_ref().map(|assignment| assignment.source),
            screen: false,
            detail: after
                .as_ref()
                .map(|assignment| assignment.detail)
                .unwrap_or_default(),
            quality,
        })
        .collect()
}

impl SourceRequest {
    /// Body of the `applyChannelParameters` link, the signaling twin of the data-channel `sr` message.
    pub fn body(&self, sequence_number: u64) -> Value {
        let limits = if self.screen {
            SCREEN_REQUEST
        } else {
            self.detail.capped(self.quality).limits()
        };
        let control = json!({
            "controlVideoStreaming": {
                "sequenceNumber": sequence_number,
                "controlInfo": {
                    "sourceId": self.source.map_or(NO_SOURCE, i64::from),
                    "streamMsid": self.stream_id,
                    "fmtParams": [{
                        "max-fs": limits.max_fs,
                        "max-mbps": limits.max_mbps,
                        "max-fps": limits.max_fps,
                        "profile-level-id": SUBSCRIBE_PROFILE,
                    }],
                },
            },
        });
        json!({
            "applyChannelParameters": {
                "multiChannelParameter": {
                    "mids": [self.mid],
                    "mediaParameter": control.to_string(),
                },
            },
        })
    }
}

pub fn send_capabilities_body(
    width: u32,
    height: u32,
    sequence_number: u64,
    quality: VideoQuality,
) -> Value {
    send_capabilities_body_for(CAMERA_MID, width, height, sequence_number, quality)
}

pub fn send_capabilities_body_for(
    camera_mid: &str,
    width: u32,
    height: u32,
    sequence_number: u64,
    quality: VideoQuality,
) -> Value {
    let ceiling = quality.capture_height().max(quality.capture_width());
    let width = width.min(ceiling);
    let height = height.min(ceiling);
    let largest_side = width.max(height);
    let layers = if capture_macroblocks(width, height) < THREE_LAYER_MIN_FS {
        2
    } else {
        SIMULCAST_RIDS.len()
    };
    let capabilities = json!({
        "maxVideoSendCapabilities": {
            "max-width": largest_side,
            "max-height": largest_side,
            "max-fps": SEND_CAPABILITY_FPS,
            "max-streams": SIMULCAST_RIDS.len(),
            "max-layers": layers,
            "sequence-number": sequence_number,
        },
    });
    json!({
        "applyChannelParameters": {
            "multiChannelParameter": {
                "mids": [camera_mid],
                "mediaParameter": capabilities.to_string(),
            },
        },
    })
}

/// Builds a send-capability body only when the camera size differs from the last one reported.
#[derive(Debug, Default)]
pub struct SendCapabilityReporter {
    last_size: Option<(u32, u32)>,
    last_quality: Option<VideoQuality>,
    sequence_number: u64,
}

impl SendCapabilityReporter {
    pub fn body_for(&mut self, size: (u32, u32), quality: VideoQuality) -> Option<Value> {
        self.body_for_mid(CAMERA_MID, size, quality)
    }

    pub fn body_for_mid(
        &mut self,
        camera_mid: &str,
        size: (u32, u32),
        quality: VideoQuality,
    ) -> Option<Value> {
        if self.last_size == Some(size) && self.last_quality == Some(quality) {
            return None;
        }
        self.last_size.replace(size);
        self.last_quality.replace(quality);
        self.sequence_number += 1;
        Some(send_capabilities_body_for(
            camera_mid,
            size.0,
            size.1,
            self.sequence_number,
            quality,
        ))
    }
}

#[derive(Default)]
struct Routes {
    keys: HashMap<String, VideoKey>,
    generations: HashMap<String, u64>,
}

/// Which picture a receive line feeds, and how wide the UI gets each person's picture.
#[derive(Clone, Default)]
pub struct VideoRouter {
    routes: Arc<Mutex<Routes>>,
    widths: Arc<Mutex<HashMap<VideoKey, u32>>>,
}

impl VideoRouter {
    pub fn set(&self, mid: &str, key: Option<VideoKey>) {
        let mut routes = self.routes.lock().expect("router lock");
        let previous = match key {
            Some(key) => routes.keys.insert(mid.to_owned(), key),
            None => routes.keys.remove(mid),
        };
        if previous.as_ref() != routes.keys.get(mid) {
            *routes.generations.entry(mid.to_owned()).or_default() += 1;
        }
    }

    /// The lines that carry somebody's picture now, in order.
    pub fn used_mids(&self) -> Vec<String> {
        let routes = self.routes.lock().expect("router lock");
        let mut mids: Vec<String> = routes.keys.keys().cloned().collect();
        mids.sort_by_key(|mid| (mid.len(), mid.clone()));
        mids
    }

    pub fn key_for(&self, mid: &str) -> Option<VideoKey> {
        self.route_for(mid).map(|(key, _)| key)
    }

    /// The key and a generation that changes whenever the line's route changes.
    pub fn route_for(&self, mid: &str) -> Option<(VideoKey, u64)> {
        let routes = self.routes.lock().expect("router lock");
        let key = routes.keys.get(mid)?.clone();
        Some((
            key,
            routes.generations.get(mid).copied().unwrap_or_default(),
        ))
    }

    pub fn is_current(&self, mid: &str, generation: u64) -> bool {
        let routes = self.routes.lock().expect("router lock");
        routes.keys.contains_key(mid)
            && routes.generations.get(mid).copied().unwrap_or_default() == generation
    }

    /// Replaces the picture widths; a key without one keeps [`VideoKey::max_width`].
    pub fn set_widths(&self, widths: HashMap<VideoKey, u32>) {
        *self.widths.lock().expect("router lock") = widths;
    }

    pub fn width_for(&self, key: &VideoKey) -> u32 {
        self.widths
            .lock()
            .expect("router lock")
            .get(key)
            .copied()
            .unwrap_or_else(|| key.max_width())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assignment(name: &str, source: u32) -> Assignment {
        Assignment {
            mri: format!("8:orgid:{name}"),
            source,
            detail: TileDetail::Stage,
        }
    }

    fn stream(mid: &str, role: LineRole, id: Option<u32>) -> StreamLine {
        StreamLine {
            mid: mid.into(),
            browser_mid: mid.into(),
            role,
            source_stream_id: id,
        }
    }

    #[test]
    fn slots_are_the_main_video_lines_after_the_camera_line() {
        let streams = vec![
            stream("0", LineRole::MainAudio, Some(201)),
            stream("1", LineRole::MainVideo, Some(202)),
            stream("2", LineRole::MainVideo, Some(203)),
            stream("3", LineRole::MainVideo, Some(204)),
            stream("4", LineRole::MainVideo, None),
            stream("5", LineRole::MainVideo, Some(206)),
            stream("11", LineRole::ScreenShare, Some(207)),
        ];
        let table = SlotTable::from_streams(&streams);
        let mids: Vec<&str> = table.people.iter().map(|slot| slot.mid.as_str()).collect();
        assert_eq!(mids, vec!["2", "3", "5"]);
        assert_eq!(
            table.screen,
            Some(ReceiveSlot {
                mid: "11".into(),
                stream_id: 207
            })
        );
    }

    #[test]
    fn a_folded_share_line_keeps_its_receive_slot() {
        let streams = vec![
            stream("1", LineRole::MainVideo, Some(202)),
            stream("10", LineRole::ScreenShare, None),
            stream("11", LineRole::ScreenShare, Some(207)),
        ];
        let table = SlotTable::from_streams(&streams);
        assert_eq!(
            table.screen,
            Some(ReceiveSlot {
                mid: "11".into(),
                stream_id: 207
            })
        );
    }

    #[test]
    fn nobody_is_dropped_while_they_are_still_wanted() {
        let held = vec![
            Some(assignment("a", 1)),
            Some(assignment("b", 2)),
            None,
            None,
        ];
        let candidates = vec![assignment("c", 3), assignment("a", 1), assignment("b", 2)];
        let next = plan_receive(&held, &candidates);
        assert_eq!(next[0], Some(assignment("a", 1)));
        assert_eq!(next[1], Some(assignment("b", 2)));
        assert_eq!(next[2], Some(assignment("c", 3)));
        assert_eq!(next[3], None);
    }

    #[test]
    fn a_new_speaker_replaces_the_least_recent_person() {
        let held: Vec<Option<Assignment>> = (1..=4)
            .map(|index| Some(assignment(&format!("p{index}"), index)))
            .collect();
        let history = vec![
            "8:orgid:p5".to_owned(),
            "8:orgid:p1".to_owned(),
            "8:orgid:p2".to_owned(),
            "8:orgid:p3".to_owned(),
        ];
        let roster = (1..=5)
            .map(|index| (format!("8:orgid:p{index}"), index))
            .collect();
        let next = plan_receive(&held, &prioritize(roster, &history, None));
        let names: Vec<&str> = next
            .iter()
            .flatten()
            .map(|held| held.mri.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["8:orgid:p1", "8:orgid:p2", "8:orgid:p3", "8:orgid:p5"]
        );
    }

    #[test]
    fn people_who_left_free_their_slot() {
        let held = vec![Some(assignment("a", 1)), Some(assignment("b", 2))];
        let next = plan_receive(&held, &[assignment("b", 2)]);
        assert_eq!(next, vec![None, Some(assignment("b", 2))]);
        let slots = vec![
            ReceiveSlot {
                mid: "2".into(),
                stream_id: 203,
            },
            ReceiveSlot {
                mid: "3".into(),
                stream_id: 204,
            },
        ];
        let requests = requests_for(&held, &next, &slots, VideoQuality::Auto);
        assert_eq!(
            requests,
            vec![SourceRequest {
                mid: "2".into(),
                stream_id: 203,
                source: None,
                screen: false,
                detail: TileDetail::Stage,
                quality: VideoQuality::Auto,
            }]
        );
    }

    #[test]
    fn a_source_request_wraps_the_control_message_like_the_web_client() {
        let request = SourceRequest {
            mid: "3".into(),
            stream_id: 204,
            source: Some(302),
            screen: false,
            detail: TileDetail::Stage,
            quality: VideoQuality::P1080,
        };
        let body = request.body(7);
        let channel = &body["applyChannelParameters"]["multiChannelParameter"];
        assert_eq!(channel["mids"], json!(["3"]));
        let parameter: Value =
            serde_json::from_str(channel["mediaParameter"].as_str().unwrap()).unwrap();
        let info = &parameter["controlVideoStreaming"]["controlInfo"];
        assert_eq!(parameter["controlVideoStreaming"]["sequenceNumber"], 7);
        assert_eq!(info["sourceId"], 302);
        assert_eq!(info["streamMsid"], 204);
        assert_eq!(info["fmtParams"][0]["max-fs"], 8160);
        assert_eq!(info["fmtParams"][0]["max-fps"], 3000);
        assert_eq!(info["fmtParams"][0]["max-mbps"], 244_800);
        assert_eq!(info["fmtParams"][0]["profile-level-id"], "64001f");
        let cleared = SourceRequest {
            source: None,
            ..request.clone()
        }
        .body(8);
        let parameter: Value = serde_json::from_str(
            cleared["applyChannelParameters"]["multiChannelParameter"]["mediaParameter"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            parameter["controlVideoStreaming"]["controlInfo"]["sourceId"],
            -1
        );
        let screen = SourceRequest {
            screen: true,
            ..request
        }
        .body(9);
        let parameter: Value = serde_json::from_str(
            screen["applyChannelParameters"]["multiChannelParameter"]["mediaParameter"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            parameter["controlVideoStreaming"]["controlInfo"]["fmtParams"][0]["max-fs"],
            8160
        );
    }

    fn want(name: &str, detail: TileDetail) -> VideoWant {
        VideoWant {
            width: 0,
            mri: format!("8:orgid:{name}"),
            detail,
        }
    }

    fn roster_of(count: u32) -> Vec<(String, u32)> {
        (1..=count)
            .map(|index| (format!("8:orgid:p{index}"), index))
            .collect()
    }

    #[test]
    fn nine_slots_hold_nine_visible_people_and_the_tenth_waits() {
        let wants: Vec<VideoWant> = (1..=10)
            .map(|index| want(&format!("p{index}"), TileDetail::Small))
            .collect();
        let candidates = prioritize(roster_of(10), &[], Some(&wants));
        let next = plan_receive(&vec![None; RECEIVE_SLOTS], &candidates);
        assert_eq!(next.iter().flatten().count(), 9);
        assert!(next.iter().flatten().all(|held| held.mri != "8:orgid:p10"));
    }

    #[test]
    fn people_outside_the_visible_tiles_get_no_slot() {
        let wants = vec![want("p2", TileDetail::Small), want("p4", TileDetail::Small)];
        let candidates = prioritize(roster_of(5), &["8:orgid:p5".to_owned()], Some(&wants));
        let mris: Vec<&str> = candidates
            .iter()
            .map(|assignment| assignment.mri.as_str())
            .collect();
        assert_eq!(mris, vec!["8:orgid:p2", "8:orgid:p4"]);
        let held = vec![Some(assignment("p5", 5)), None, None];
        let next = plan_receive(&held, &candidates);
        assert_eq!(
            next.iter()
                .flatten()
                .map(|held| held.mri.as_str())
                .collect::<Vec<_>>(),
            vec!["8:orgid:p2", "8:orgid:p4"]
        );
    }

    #[test]
    fn nobody_visible_means_no_subscription() {
        assert!(prioritize(roster_of(3), &[], Some(&[])).is_empty());
    }

    #[test]
    fn a_person_who_moves_to_the_stage_keeps_the_slot_and_gets_the_large_request() {
        let small = Assignment {
            detail: TileDetail::Small,
            ..assignment("a", 1)
        };
        let held = vec![None, Some(small), None];
        let wants = vec![want("a", TileDetail::Stage)];
        let next = plan_receive(
            &held,
            &prioritize(vec![("8:orgid:a".to_owned(), 1)], &[], Some(&wants)),
        );
        assert_eq!(next, vec![None, Some(assignment("a", 1)), None]);
        let slots: Vec<ReceiveSlot> = (0..3)
            .map(|index| ReceiveSlot {
                mid: format!("{}", index + 2),
                stream_id: 203 + index,
            })
            .collect();
        let requests = requests_for(&held, &next, &slots, VideoQuality::Auto);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].mid, "3");
        assert_eq!(requests[0].detail, TileDetail::Stage);
    }

    #[test]
    fn stage_and_small_tiles_ask_for_different_resolutions() {
        let fmt_for = |detail, quality| {
            let request = SourceRequest {
                mid: "2".into(),
                stream_id: 203,
                source: Some(1),
                screen: false,
                detail,
                quality,
            };
            let body = request.body(1);
            let parameter: Value = serde_json::from_str(
                body["applyChannelParameters"]["multiChannelParameter"]["mediaParameter"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            let fmt = &parameter["controlVideoStreaming"]["controlInfo"]["fmtParams"][0];
            (fmt["max-fs"].clone(), fmt["max-mbps"].clone())
        };
        let (p360, p720, p1080) = (
            (json!(920), json!(27_600)),
            (json!(3600), json!(108_000)),
            (json!(8160), json!(244_800)),
        );
        for (quality, stage) in [
            (VideoQuality::Auto, &p720),
            (VideoQuality::P720, &p720),
            (VideoQuality::P1080, &p1080),
        ] {
            assert_eq!(&fmt_for(TileDetail::Stage, quality), stage, "{quality:?}");
            assert_eq!(fmt_for(TileDetail::Medium, quality), p720, "{quality:?}");
            assert_eq!(fmt_for(TileDetail::Small, quality), p360, "{quality:?}");
        }
    }

    #[test]
    fn a_tile_asks_for_the_smallest_picture_that_fills_it() {
        assert_eq!(TileDetail::for_width(320., None), TileDetail::Small);
        assert_eq!(TileDetail::for_width(853., None), TileDetail::Small);
        assert_eq!(TileDetail::for_width(900., None), TileDetail::Medium);
        assert_eq!(TileDetail::for_width(1706., None), TileDetail::Medium);
        assert_eq!(TileDetail::for_width(1800., None), TileDetail::Stage);
    }

    #[test]
    fn a_tile_steps_up_at_once_and_down_only_when_clearly_smaller() {
        let medium = Some(TileDetail::Medium);
        assert_eq!(
            TileDetail::for_width(900., Some(TileDetail::Small)),
            TileDetail::Medium
        );
        // Medium went up at 853 px; it stays down to 0.85 of that.
        assert_eq!(TileDetail::for_width(840., medium), TileDetail::Medium);
        assert_eq!(TileDetail::for_width(726., medium), TileDetail::Medium);
        assert_eq!(TileDetail::for_width(720., medium), TileDetail::Small);
        let stage = Some(TileDetail::Stage);
        assert_eq!(TileDetail::for_width(1500., stage), TileDetail::Stage);
        assert_eq!(TileDetail::for_width(1400., stage), TileDetail::Medium);
        assert_eq!(TileDetail::for_width(400., stage), TileDetail::Small);
    }

    #[test]
    fn resizing_back_and_forth_over_a_step_changes_the_request_once() {
        let mut held = None;
        let mut changes = 0;
        for width in [800., 860., 840., 870., 830., 860., 845.] {
            let next = TileDetail::for_width(width, held);
            if held.is_some() && Some(next) != held {
                changes += 1;
            }
            held = Some(next);
        }
        assert_eq!(changes, 1);
    }

    #[test]
    fn only_the_1080p_setting_asks_for_1080p() {
        assert_eq!(
            TileDetail::Stage.capped(VideoQuality::Auto),
            TileDetail::Medium
        );
        assert_eq!(
            TileDetail::Stage.capped(VideoQuality::P720),
            TileDetail::Medium
        );
        assert_eq!(
            TileDetail::Stage.capped(VideoQuality::P1080),
            TileDetail::Stage
        );
        assert_eq!(
            TileDetail::Small.capped(VideoQuality::P1080),
            TileDetail::Small
        );
    }

    #[test]
    fn the_ui_picture_is_no_wider_than_the_tile_or_the_request() {
        let want = |detail, width| VideoWant {
            mri: "8:orgid:a".into(),
            detail,
            width,
        };
        let auto = VideoQuality::Auto;
        assert_eq!(want(TileDetail::Small, 400).ui_width(auto), 400);
        assert_eq!(want(TileDetail::Small, 840).ui_width(auto), 640);
        assert_eq!(want(TileDetail::Medium, 1000).ui_width(auto), 1000);
        assert_eq!(want(TileDetail::Stage, 1900).ui_width(auto), 1280);
        assert_eq!(
            want(TileDetail::Stage, 1900).ui_width(VideoQuality::P1080),
            1900
        );
        assert_eq!(
            want(TileDetail::Stage, 2400).ui_width(VideoQuality::P1080),
            1920
        );
        assert_eq!(want(TileDetail::Medium, 0).ui_width(auto), PERSON_MAX_WIDTH);
    }

    #[test]
    fn the_router_keeps_a_width_per_person_and_the_screen_its_own() {
        let router = VideoRouter::default();
        let person = VideoKey::Person("8:orgid:a".into());
        router.set("2", Some(person.clone()));
        router.set("11", Some(VideoKey::Screen));
        let width_of = |mid: &str| router.key_for(mid).map(|key| router.width_for(&key));
        assert_eq!(width_of("2"), Some(PERSON_MAX_WIDTH));
        let route = router.route_for("2");
        router.set_widths(HashMap::from([(person, 1000)]));
        assert_eq!(width_of("2"), Some(1000));
        // A new width is not a new route: frames on their way stay valid.
        assert_eq!(router.route_for("2"), route);
        assert_eq!(width_of("11"), Some(crate::video_frame::SCREEN_MAX_WIDTH));
        router.set("2", None);
        assert_eq!(width_of("2"), None);
    }

    #[test]
    fn media_descriptions_tell_the_mixer_what_a_line_does() {
        assert_eq!(
            MediaDescription::camera(true).wire(),
            json!({"mid": "1", "direction": "sendrecv", "label": "main-video"})
        );
        assert_eq!(
            MediaDescription::camera(false).wire(),
            json!({"mid": "1", "direction": "recvonly"})
        );
        assert_eq!(
            MediaDescription::share(true).wire(),
            json!({"mid": "11", "direction": "sendonly", "label": "applicationsharing-video"})
        );
        assert_eq!(
            MediaDescription::share(true).with_replacement().wire(),
            json!({
                "mid": "11",
                "direction": "sendonly",
                "label": "applicationsharing-video",
                "replacementContext": {"scope": "all"}
            })
        );
        assert_eq!(
            MediaDescription::share(false).with_replacement().wire(),
            json!({"mid": "11", "direction": "recvonly"})
        );
        assert_eq!(
            MediaDescription::camera_line("7", true).wire(),
            json!({"mid": "7", "direction": "sendrecv", "label": "main-video"})
        );
    }

    #[test]
    fn the_router_follows_assignments() {
        let router = VideoRouter::default();
        assert_eq!(router.key_for("2"), None);
        router.set("2", Some(VideoKey::Person("8:orgid:a".into())));
        assert_eq!(
            router.key_for("2"),
            Some(VideoKey::Person("8:orgid:a".into()))
        );
        router.set("2", None);
        assert_eq!(router.key_for("2"), None);
    }

    #[test]
    fn send_capabilities_name_the_camera_mid_and_the_largest_side() {
        let body = send_capabilities_body(1280, 720, 4, VideoQuality::Auto);
        let channel = &body["applyChannelParameters"]["multiChannelParameter"];
        assert_eq!(channel["mids"], json!(["1"]));
        let parameter: Value =
            serde_json::from_str(channel["mediaParameter"].as_str().unwrap()).unwrap();
        assert_eq!(
            parameter,
            json!({"maxVideoSendCapabilities": {
                "max-width": 1280, "max-height": 1280, "max-fps": 30, "max-streams": 3, "max-layers": 3, "sequence-number": 4
            }})
        );
        let small: Value = serde_json::from_str(
            send_capabilities_body(480, 270, 1, VideoQuality::Auto)["applyChannelParameters"]
                ["multiChannelParameter"]["mediaParameter"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(small["maxVideoSendCapabilities"]["max-layers"], 2);
        let clamped: Value =
            serde_json::from_str(
                send_capabilities_body(3840, 2160, 1, VideoQuality::P720)["applyChannelParameters"]
                    ["multiChannelParameter"]["mediaParameter"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(clamped["maxVideoSendCapabilities"]["max-width"], 1280);
        assert_eq!(clamped["maxVideoSendCapabilities"]["max-height"], 1280);
    }

    #[test]
    fn the_reporter_skips_a_repeated_size_and_counts_sequences() {
        let mut reporter = SendCapabilityReporter::default();
        assert!(reporter.body_for((1280, 720), VideoQuality::Auto).is_some());
        assert!(reporter.body_for((1280, 720), VideoQuality::Auto).is_none());
        let body = reporter.body_for((640, 480), VideoQuality::Auto).unwrap();
        let parameter: Value = serde_json::from_str(
            body["applyChannelParameters"]["multiChannelParameter"]["mediaParameter"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(parameter["maxVideoSendCapabilities"]["sequence-number"], 2);
        assert!(reporter.body_for((640, 480), VideoQuality::P720).is_some());
    }
}
