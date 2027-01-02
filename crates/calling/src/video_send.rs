use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libwebrtc::media_stream_track::MediaStreamTrack;
use libwebrtc::peer_connection_factory::PeerConnectionFactory;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::rtp_parameters::DegradationPreference;
use libwebrtc::rtp_sender::RtpSender;
#[cfg(any(target_os = "linux", windows))]
use libwebrtc::rtp_sender::VideoEncoderBackend;
use libwebrtc::rtp_transceiver::{RtpTransceiver, RtpTransceiverDirection};
use libwebrtc::video_frame::{I420Buffer, VideoBuffer, VideoFrame, VideoRotation};
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_source::native::NativeVideoSource;
use libwebrtc::video_track::RtcVideoTrack;
use libwebrtc::{RtcError, RtcErrorType};
use tokio::sync::mpsc::UnboundedSender;

use crate::background::BackgroundPicture;
use crate::blur::BlurSettings;
use crate::camera::{
    CameraBinding, CameraCaptureStats, CameraCheck, CameraDevice, CameraInventory, CameraSelection,
    MISSING_CAMERA_DETAIL, default_camera_key_for_inventory, missing_camera_changed,
    resolved_choice_for_inventory, start_camera,
};
use crate::capture::Capture;
use crate::control::{CallCommand, CallUpdate};
use crate::devices::DeviceChoice;
use crate::effects::CameraEffects;
use crate::error::{Error, Result};
use crate::notices::{CAMERA_STOPPED_NOTICE, SCREEN_SHARE_STOPPED_NOTICE, notice_with_detail};
use crate::presenter_mode::{PresenterMode, PresenterOverlay};
use crate::running_camera::RunningCamera;
use crate::screen::{
    PortalFollowUp, ScreenFrame, ShareKind, ShareSource, start_portal_capture_frames,
    start_screen_capture_frames,
};
use crate::send_control::{
    EncoderLimits, LayerPlan, SendLimit, encoder_limits, keyframe_rids, largest_max_fs, plan_layers,
};
use crate::timeline::Timeline;
use crate::urgent::{FrameStop, Urgent};
use crate::video_frame::{
    FrameGate, PERSON_FPS, SCREEN_FPS, VideoHub, VideoKey, surface_from_i420,
};
use crate::video_layout::VideoLines;
use crate::video_pattern::{PatternKind, spawn_pattern};
use crate::video_quality::VideoQuality;

pub const VIDEO_MODE_ENV: &str = "CALLING_VIDEO";
const CAMERA_LABEL: &str = "camera";
const SCREEN_LABEL: &str = "screen";
pub const SCREEN_SHARE_FPS: u32 = 15;
pub const MOTION_SHARE_FPS: u32 = 30;
/// The mixer never allows a share more than 15 fps and names 3.75 or 7.5 while it still measures
/// the line, but it passes on every frame it gets. Only its lowest step means a bad line.
const MOTION_MIN_MIXER_FPS: f64 = 3.;

/// How many frames of a share to send per second. A share optimized for video goes over the
/// mixer's limit; the mixer's bitrate limit still holds.
fn share_framerate(local: f64, mixer: Option<f64>) -> f64 {
    match mixer {
        Some(limit) if local > f64::from(SCREEN_SHARE_FPS) && limit >= MOTION_MIN_MIXER_FPS => {
            local
        }
        Some(limit) => local.min(limit),
        None => local,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoMode {
    #[default]
    Platform,
    Pattern,
    Off,
}

impl VideoMode {
    pub fn from_env() -> Self {
        Self::parse(std::env::var(VIDEO_MODE_ENV).ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::to_ascii_lowercase).as_deref() {
            Some("pattern") => VideoMode::Pattern,
            Some("off") => VideoMode::Off,
            _ => VideoMode::Platform,
        }
    }
}

/// How often the last picture of a paused share goes out again, so somebody who joins sees it.
const PAUSED_SHARE_REPEAT: Duration = Duration::from_secs(1);

/// A share the user paused: the others keep the last picture, nothing newer leaves the computer.
#[derive(Default)]
struct ShareFreeze {
    frozen: bool,
    last: Option<ScreenFrame>,
    repeated: Option<Instant>,
}

fn lock(freeze: &Mutex<ShareFreeze>) -> MutexGuard<'_, ShareFreeze> {
    freeze.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where a captured frame goes: the encoder source and, for the self view, the UI hub.
pub struct LocalSink {
    freeze: Option<Arc<Mutex<ShareFreeze>>>,
    camera_generation: Option<u64>,
    source: NativeVideoSource,
    self_view: Option<(Arc<VideoHub>, VideoKey, FrameGate)>,
    mirror: Option<Arc<BlurSettings>>,
    presenter: Option<PresenterOverlay>,
    frame_size: Option<Arc<AtomicU64>>,
    closed: Arc<AtomicBool>,
}

impl LocalSink {
    pub fn new(source: NativeVideoSource, hub: Option<(Arc<VideoHub>, VideoKey)>) -> Self {
        let camera_generation = hub.as_ref().and_then(|(hub, key)| {
            (*key == VideoKey::LocalCamera).then(|| hub.camera_generation())
        });
        let self_view = hub.map(|(hub, key)| {
            let fps = if matches!(key, VideoKey::LocalScreen) {
                SCREEN_FPS
            } else {
                PERSON_FPS
            };
            (hub, key, FrameGate::new(fps))
        });
        LocalSink {
            freeze: None,
            camera_generation,
            source,
            self_view,
            mirror: None,
            presenter: None,
            frame_size: None,
            closed: Arc::default(),
        }
    }

    fn frozen_by(mut self, freeze: Arc<Mutex<ShareFreeze>>) -> Self {
        self.freeze = Some(freeze);
        self
    }

    pub fn reporting_size(mut self, frame_size: Arc<AtomicU64>) -> Self {
        self.frame_size = Some(frame_size);
        self
    }

    pub fn mirrored_by(mut self, settings: Arc<BlurSettings>) -> Self {
        self.mirror = Some(settings);
        self
    }

    pub fn with_presenter(mut self, settings: Arc<BlurSettings>) -> Self {
        self.presenter = Some(PresenterOverlay::new(settings));
        self
    }

    pub fn push(&mut self, buffer: I420Buffer) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let freeze = self.freeze.clone();
        let mut freeze = freeze.as_ref().map(|freeze| lock(freeze));
        if freeze.as_ref().is_some_and(|freeze| freeze.frozen) {
            return;
        }
        let buffer = match &mut self.presenter {
            Some(overlay) => overlay.apply(buffer),
            None => buffer,
        };
        if let Some(frame_size) = &self.frame_size {
            frame_size.store(
                pack_size(buffer.width(), buffer.height()),
                Ordering::Relaxed,
            );
        }
        let frame = frame_of_now(buffer);
        self.source.capture_frame(&frame);
        let Some((hub, key, gate)) = &mut self.self_view else {
            if let Some(freeze) = &mut freeze {
                freeze.last = Some(ScreenFrame::I420(frame.buffer));
            }
            return;
        };
        if *key == VideoKey::LocalCamera && !hub.self_view_enabled() {
            return;
        }
        if gate.admit(Instant::now()) {
            let mirror = self
                .mirror
                .as_ref()
                .is_some_and(|settings| settings.effects().mirror);
            if let Some(surface) = surface_from_i420(frame.buffer, key.max_width(), mirror) {
                hub.publish_surface_if(key.clone(), surface, || {
                    self.camera_generation
                        .is_none_or(|generation| generation == hub.camera_generation())
                });
            }
        }
    }

    pub fn push_screen(&mut self, frame: ScreenFrame) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        match frame {
            ScreenFrame::I420(buffer) => self.push(buffer),
            #[cfg(target_os = "linux")]
            ScreenFrame::Native(native) => {
                if self
                    .presenter
                    .as_ref()
                    .is_some_and(PresenterOverlay::is_active)
                {
                    if let Some(i420) = native.try_to_i420() {
                        self.push(i420);
                    }
                    return;
                }
                let mut freeze = self.freeze.as_ref().map(|freeze| lock(freeze));
                if freeze.as_ref().is_some_and(|freeze| freeze.frozen) {
                    return;
                }
                if let Some(frame_size) = &self.frame_size {
                    frame_size.store(
                        pack_size(native.width(), native.height()),
                        Ordering::Relaxed,
                    );
                }
                let frame = frame_of_now(native);
                self.source.capture_frame(&frame);
                if let Some(freeze) = &mut freeze {
                    freeze.last = Some(ScreenFrame::Native(frame.buffer));
                }
            }
        }
    }
}

fn frame_of_now<T: AsRef<dyn VideoBuffer>>(buffer: T) -> VideoFrame<T> {
    let mut frame = VideoFrame::new(VideoRotation::VideoRotation0, buffer);
    frame.timestamp_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_micros() as i64);
    frame
}

fn pack_size(width: u32, height: u32) -> u64 {
    (u64::from(width) << 32) | u64::from(height)
}

fn unpack_size(packed: u64) -> Option<(u32, u32)> {
    let (width, height) = ((packed >> 32) as u32, packed as u32);
    (width > 0 && height > 0).then_some((width, height))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BitrateCap {
    Preserve,
    Set(Option<u64>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendSource {
    Camera,
    Screen,
}

struct Outgoing {
    source: NativeVideoSource,
    track: RtcVideoTrack,
    capture: Option<Capture>,
    frame_size: Arc<AtomicU64>,
    requested: Option<RequestedLimits>,
}

struct RequestedLimits {
    limits: Vec<SendLimit>,
    applied_for: Option<(u32, u32)>,
}

impl Outgoing {
    fn new(
        factory: &PeerConnectionFactory,
        label: &str,
        kind: PatternKind,
        screencast: bool,
    ) -> Self {
        let (width, height) = kind.size();
        let resolution = VideoResolution { width, height };
        // Black frames before the first camera picture would set the encoders up for their size,
        // and the first picture would set them all up again.
        let source = if screencast {
            NativeVideoSource::new(resolution, true)
        } else {
            NativeVideoSource::new_without_keepalive(resolution, false)
        };
        let track = factory.create_video_track(label, source.clone());
        Outgoing {
            source,
            track,
            capture: None,
            frame_size: Arc::new(AtomicU64::new(0)),
            requested: None,
        }
    }
}

/// On Linux and Windows, screen share defaults to the software encoder (OpenH264 in screen-content
/// mode): VA-API, NVENC and Media Foundation have no such mode, and shared text turns into 8x8 and
/// 16x16 blocks (#919, #1708). Measured on Windows with fast scrolling code, 2124x888 at
/// 1.8 Mbit/s: 27 dB and 11 fps with Media Foundation, 42 dB and 15 fps with OpenH264.
/// libwebrtc still creates the first encoder automatically and switches to the software one at the
/// first bitrate or resolution update, so the first frames of a default share may come from the
/// hardware.
///
/// On Wayland, `LK_ENABLE_VAAPI_DMABUF=1` with VA-API and PipeWire available keeps the automatic
/// hardware encoder so PipeWire DMA-BUF frames stay zero-copy through VA-API VPP and H.264 encode
/// (`LK_DISABLE_VAAPI_DMABUF=1` overrides it).
#[cfg(any(target_os = "linux", windows))]
pub(crate) fn prefer_share_encoder(sender: &RtpSender) {
    #[cfg(target_os = "linux")]
    if crate::wayland_dmabuf::should_use_vaapi_share_encoder() {
        return;
    }
    sender.set_video_encoder_backend(VideoEncoderBackend::Software);
}

/// macOS keeps the automatic choice: nobody has seen blocks from VideoToolbox.
#[cfg(not(any(target_os = "linux", windows)))]
pub(crate) fn prefer_share_encoder(_sender: &RtpSender) {}

/// Camera and screen share of the local user; frames come from devices or a generated pattern.
pub struct LocalVideo {
    mode: VideoMode,
    hub: Arc<VideoHub>,
    updates: UnboundedSender<CallUpdate>,
    commands: Option<UnboundedSender<CallCommand>>,
    camera_generation: Arc<AtomicU64>,
    share_generation: Arc<AtomicU64>,
    camera: Outgoing,
    screen: Outgoing,
    lines: Option<VideoLines>,
    blur: Arc<BlurSettings>,
    share_fps: Arc<AtomicU32>,
    camera_preview: bool,
    camera_sink_closed: Arc<AtomicBool>,
    preview_binding: Option<CameraBinding>,
    quality: VideoQuality,
    camera_stats: Arc<CameraCaptureStats>,
    timeline: Option<Timeline>,
    portal_generation: u64,
    portal_armed: bool,
    portal_keep: bool,
    /// The desktop dialog already bound the PipeWire stream. Later `StartShare`
    /// commands must attach that capturer, not replace it.
    portal_bound: bool,
    /// libwebrtc refuses sender parameters on a line whose offer was rolled
    /// back until the next offer is set. They are applied after that answer.
    share_parameters_pending: bool,
    /// Our own hold of a direct call: the share keeps its line and its capture but sends nothing.
    share_paused: bool,
    /// The share should send again after a pause, but libwebrtc refused.
    share_continue_refused: bool,
    /// The user's own pause. Every capture gets a new one, so another source starts unpaused.
    share_freeze: Arc<Mutex<ShareFreeze>>,
    camera_bitrate_cap: Option<u64>,
    /// The saved camera choice the call report already named as missing.
    missing_camera_reported: Arc<Mutex<Option<DeviceChoice>>>,
    /// The camera the running capture thread resolved to, once it listed
    /// the cameras. Each capture gets its own slot.
    camera_target: Arc<Mutex<Option<DeviceChoice>>>,
    urgent: Option<Arc<Urgent>>,
}

impl LocalVideo {
    pub fn new(
        factory: &PeerConnectionFactory,
        mode: VideoMode,
        hub: Arc<VideoHub>,
        updates: UnboundedSender<CallUpdate>,
    ) -> Self {
        LocalVideo {
            mode,
            hub,
            updates,
            commands: None,
            camera_generation: Arc::new(AtomicU64::new(0)),
            share_generation: Arc::new(AtomicU64::new(0)),
            camera: Outgoing::new(factory, CAMERA_LABEL, PatternKind::Camera, false),
            screen: Outgoing::new(factory, SCREEN_LABEL, PatternKind::Screen, true),
            lines: None,
            blur: Arc::new(BlurSettings::default()),
            share_fps: Arc::new(AtomicU32::new(SCREEN_SHARE_FPS)),
            camera_preview: false,
            camera_sink_closed: Arc::default(),
            preview_binding: None,
            quality: VideoQuality::default(),
            camera_stats: CameraCaptureStats::new(),
            timeline: None,
            portal_generation: 0,
            portal_armed: false,
            portal_keep: false,
            portal_bound: false,
            share_parameters_pending: false,
            share_paused: false,
            share_continue_refused: false,
            share_freeze: Arc::default(),
            camera_bitrate_cap: None,
            missing_camera_reported: Arc::default(),
            camera_target: Arc::default(),
            urgent: None,
        }
    }

    pub(crate) fn attach_urgent(&mut self, urgent: Arc<Urgent>) {
        self.urgent = Some(urgent);
    }

    pub fn attach_commands(&mut self, commands: UnboundedSender<CallCommand>) {
        self.commands = Some(commands);
    }

    pub fn attach_timeline(&mut self, timeline: Timeline) {
        self.timeline = Some(timeline);
    }

    pub fn video_quality(&self) -> VideoQuality {
        self.quality
    }

    pub fn set_video_quality(&mut self, quality: VideoQuality) {
        self.quality = quality;
    }

    /// Reopens a running camera only for another quality: opening it takes seconds.
    pub fn change_video_quality(
        &mut self,
        quality: VideoQuality,
        choice: &DeviceChoice,
    ) -> Result<()> {
        if self.quality == quality {
            return Ok(());
        }
        self.quality = quality;
        self.refresh_camera_capture(choice)
    }

    pub fn set_motion(&mut self, motion: bool) {
        self.share_fps.store(
            if motion {
                MOTION_SHARE_FPS
            } else {
                SCREEN_SHARE_FPS
            },
            Ordering::Relaxed,
        );
        if let Some(share) = self
            .lines
            .as_ref()
            .and_then(|lines| lines.share.as_ref())
            .filter(|_| self.share_live())
        {
            let _ = Self::apply_share_parameters(
                &share.sender(),
                self.effective_share_fps_limit(),
                None,
            );
        }
    }

    pub fn set_presenter_mode(&self, mode: PresenterMode) {
        self.blur.set_presenter_mode(mode);
    }

    fn share_fps_limit(&self) -> f64 {
        f64::from(self.share_fps.load(Ordering::Relaxed))
    }

    fn effective_share_fps_limit(&self) -> f64 {
        let local = self.share_fps_limit();
        let frame = unpack_size(self.screen.frame_size.load(Ordering::Relaxed));
        let mixer = self
            .screen
            .requested
            .as_ref()
            .and_then(|requested| requested.limits.first())
            .and_then(|limit| encoder_limits(limit, frame).max_framerate);
        share_framerate(local, mixer)
    }

    fn apply_share_parameters(
        sender: &RtpSender,
        framerate_limit: f64,
        activate: Option<bool>,
    ) -> Result<()> {
        Self::set_share_parameters(sender, framerate_limit, activate)
            .map_err(|error| Error::Webrtc(error.to_string()))
    }

    fn set_share_parameters(
        sender: &RtpSender,
        framerate_limit: f64,
        activate: Option<bool>,
    ) -> std::result::Result<(), RtcError> {
        let mut parameters = sender.parameters();
        // Software H.264 (OpenH264) screen-content rate control floors QP at
        // 26, above libwebrtc's H.264 QualityScaler low threshold (24), so
        // MaintainFramerate cannot recover after a downscale.
        parameters.set_degradation_preference(DegradationPreference::MaintainResolution);
        for encoding in &mut parameters.encodings {
            encoding.max_framerate = Some(framerate_limit);
            if let Some(active) = activate {
                encoding.active = active;
            }
        }
        sender.set_parameters(parameters)
    }

    fn outgoing_mut(&mut self, source: SendSource) -> &mut Outgoing {
        match source {
            SendSource::Camera => &mut self.camera,
            SendSource::Screen => &mut self.screen,
        }
    }

    /// The size a source sends. Before the first camera picture it is the size the camera is
    /// opened with, so limits that came early are in place when the encoders start.
    fn frame_size_of(&self, source: SendSource) -> Option<(u32, u32)> {
        let outgoing = match source {
            SendSource::Camera => &self.camera,
            SendSource::Screen => &self.screen,
        };
        unpack_size(outgoing.frame_size.load(Ordering::Relaxed)).or_else(|| {
            (source == SendSource::Camera && self.mode == VideoMode::Platform && self.camera_on())
                .then(|| (self.quality.capture_width(), self.quality.capture_height()))
        })
    }

    fn sender_of(&self, source: SendSource) -> Option<RtpSender> {
        let lines = self.lines.as_ref()?;
        match source {
            SendSource::Camera => Some(lines.camera.sender()),
            SendSource::Screen => lines.share.as_ref().map(|share| share.sender()),
        }
    }

    pub fn apply_send_limit(
        &mut self,
        source: SendSource,
        limits: &[SendLimit],
    ) -> Result<Option<Vec<LayerPlan>>> {
        if source == SendSource::Camera {
            self.blur.set_send_max_fs(largest_max_fs(limits));
        }
        let sending = match source {
            SendSource::Camera => self.camera_on(),
            // A paused share takes its limits when it continues.
            SendSource::Screen => self.share_live() && !self.share_paused,
        };
        let Some(sender) = self.sender_of(source).filter(|_| sending) else {
            // The controller often sends the limit before the source exists.
            // Keep it. A repeat of the same limit is dropped by the filter,
            // and refresh applies this copy once sending and a frame size exist.
            self.outgoing_mut(source).requested = Some(RequestedLimits {
                limits: limits.to_vec(),
                applied_for: None,
            });
            return Ok(None);
        };
        let share_fps = self.share_fps_limit();
        let frame = self.frame_size_of(source);
        self.outgoing_mut(source).requested = Some(RequestedLimits {
            limits: limits.to_vec(),
            applied_for: frame,
        });
        let rids: Vec<String> = sender
            .parameters()
            .encodings
            .into_iter()
            .map(|encoding| encoding.rid)
            .collect();
        if rids.len() > 1 {
            let mut plans = plan_layers(limits, frame, &rids);
            if source == SendSource::Camera {
                Self::apply_bitrate_cap_to_plans(&mut plans, self.camera_bitrate_cap);
            } else {
                Self::apply_framerate_cap_to_plans(&mut plans, share_fps);
            }
            Self::set_layers(&sender, &plans)?;
            let rids = keyframe_rids(&plans);
            if !rids.is_empty() {
                sender
                    .generate_key_frame(&rids)
                    .map_err(|error| Error::Webrtc(error.to_string()))?;
            }
            return Ok(Some(plans));
        }
        let Some(limit) = limits.first() else {
            return Ok(None);
        };
        let mut encoder = encoder_limits(limit, frame);
        if source == SendSource::Camera {
            if let Some(cap) = self.camera_bitrate_cap {
                encoder.max_bitrate = Some(encoder.max_bitrate.map_or(cap, |max| max.min(cap)));
            }
        } else {
            encoder.max_framerate = Some(share_framerate(share_fps, encoder.max_framerate));
        }
        Self::set_limits(&sender, &encoder)?;
        if limit.keyframe {
            sender
                .generate_key_frame(&[])
                .map_err(|error| Error::Webrtc(error.to_string()))?;
        }
        Ok(Some(vec![LayerPlan {
            rid: rids.into_iter().next().unwrap_or_default(),
            active: true,
            limits: Some(encoder),
            keyframe: limit.keyframe,
        }]))
    }

    fn apply_bitrate_cap_to_plans(plans: &mut [LayerPlan], cap: Option<u64>) {
        let Some(cap) = cap else { return };
        for plan in plans {
            if let Some(limits) = plan.limits.as_mut() {
                limits.max_bitrate = Some(limits.max_bitrate.map_or(cap, |max| max.min(cap)));
            }
        }
    }

    fn apply_framerate_cap_to_plans(plans: &mut [LayerPlan], cap: f64) {
        for plan in plans {
            if let Some(limits) = plan.limits.as_mut() {
                limits.max_framerate = Some(share_framerate(cap, limits.max_framerate));
            }
        }
    }

    /// The mixer sends its limits once, often before the first frame tells the size to scale from.
    pub fn refresh_send_limits(&mut self) -> Vec<(SendSource, Result<Option<Vec<LayerPlan>>>)> {
        let mut refreshed = Vec::new();
        for source in [SendSource::Camera, SendSource::Screen] {
            let outgoing = match source {
                SendSource::Camera => &self.camera,
                SendSource::Screen => &self.screen,
            };
            let frame = self.frame_size_of(source);
            let Some(requested) = outgoing
                .requested
                .as_ref()
                .filter(|requested| frame.is_some() && requested.applied_for != frame)
            else {
                continue;
            };
            let limits = requested.limits.clone();
            refreshed.push((source, self.apply_send_limit(source, &limits)));
        }
        refreshed
    }

    /// Applies a limit that was waiting for this source and writes it on the call report.
    /// The drive loop only records a refresh it performs itself.
    fn record_refreshed_send_limits(&mut self) {
        let Some(timeline) = self.timeline.clone() else {
            self.refresh_send_limits();
            return;
        };
        for (source, refreshed) in self.refresh_send_limits() {
            match refreshed {
                Ok(Some(plans)) => {
                    timeline.record("send limits", format!("{source:?} {plans:?}"));
                }
                Ok(None) => {}
                Err(error) => timeline.record("send limits failed", error.to_string()),
            }
        }
    }

    fn set_layers(sender: &RtpSender, plans: &[LayerPlan]) -> Result<()> {
        let mut parameters = sender.parameters();
        for encoding in &mut parameters.encodings {
            let Some(plan) = plans.iter().find(|plan| plan.rid == encoding.rid) else {
                continue;
            };
            encoding.active = plan.active;
            let Some(limits) = &plan.limits else { continue };
            encoding.scale_resolution_down_by = Some(limits.scale_down_by);
            if let Some(framerate) = limits.max_framerate {
                encoding.max_framerate = Some(framerate);
            }
            encoding.max_bitrate = limits.max_bitrate;
        }
        sender
            .set_parameters(parameters)
            .map_err(|error| Error::Webrtc(error.to_string()))
    }

    fn set_limits(sender: &RtpSender, limits: &EncoderLimits) -> Result<()> {
        let mut parameters = sender.parameters();
        for encoding in &mut parameters.encodings {
            encoding.scale_resolution_down_by = Some(limits.scale_down_by);
            if let Some(framerate) = limits.max_framerate {
                encoding.max_framerate = Some(framerate);
            }
            encoding.max_bitrate = limits.max_bitrate;
        }
        sender
            .set_parameters(parameters)
            .map_err(|error| Error::Webrtc(error.to_string()))
    }

    pub fn camera_size(&self) -> Option<(u32, u32)> {
        unpack_size(self.camera.frame_size.load(Ordering::Relaxed)).filter(|_| self.camera_on())
    }

    pub fn wait_for_background(&self) {
        self.blur.wait_for_background();
    }

    pub(crate) fn begin_picture_load(&self) -> crate::blur::PictureLoad {
        self.blur.begin_picture_load()
    }

    pub fn set_background(&self, enabled: bool, picture: Option<Arc<BackgroundPicture>>) {
        self.blur.set_background(enabled, picture);
    }

    pub fn set_light_blur(&self, light: bool) {
        self.blur.set_light_blur(light);
    }

    pub fn set_effects(&self, effects: CameraEffects) {
        self.blur.set_effects(effects);
    }

    pub fn camera_track(&self) -> RtcVideoTrack {
        self.camera.track.clone()
    }

    pub fn share_track(&self) -> RtcVideoTrack {
        self.screen.track.clone()
    }

    pub fn take_effects_failure(&self) -> bool {
        self.blur.take_unavailable()
    }

    pub fn drain_compositor_events(&self) -> Vec<String> {
        self.blur.drain_compositor_events()
    }

    pub fn blur_average_ms(&self) -> Option<f32> {
        (self.camera_on() && self.blur.active()).then(|| self.blur.average_ms())
    }

    pub fn blur_model(&self) -> Option<&'static str> {
        (self.camera_on() && self.blur.active())
            .then(|| self.blur.model())
            .filter(|model| !model.is_empty())
    }

    pub fn effects_label(&self) -> String {
        let effects = self.blur.effects();
        let flag = |on: bool| if on { "on" } else { "off" };
        format!(
            "blur={} compose={} presenter={} framing={} brightness={} soft_focus={}",
            flag(self.blur.enabled()),
            if self.blur.composed_on_gpu() {
                "gpu"
            } else {
                "cpu"
            },
            self.blur.presenter_mode().name(),
            flag(effects.auto_framing),
            flag(effects.adjust_brightness),
            flag(effects.soft_focus)
        )
    }

    pub fn has_lines(&self) -> bool {
        self.lines.is_some()
    }

    pub fn clear_lines(&mut self) {
        self.share_parameters_pending = false;
        if let Some(requested) = self.camera.requested.as_mut() {
            requested.applied_for = None;
        }
        if let Some(requested) = self.screen.requested.as_mut() {
            requested.applied_for = None;
        }
        if let Some(lines) = self.lines.take() {
            Self::clear_line(&lines.camera);
            if let Some(share) = lines.share {
                Self::clear_line(&share);
            }
        }
    }

    pub(crate) fn clear_line(transceiver: &RtpTransceiver) {
        if transceiver.direction() == RtpTransceiverDirection::Stopped {
            return;
        }
        let sender = transceiver.sender();
        let _ = sender.set_track(None);
        let _ = Self::set_active(&sender, false);
    }

    pub fn camera_mid(&self) -> Option<String> {
        self.lines.as_ref().and_then(|lines| lines.camera.mid())
    }

    pub fn share_mid(&self) -> Option<String> {
        self.lines
            .as_ref()
            .and_then(|lines| lines.share.as_ref())
            .and_then(|share| share.mid())
    }

    /// The sharing line a share can start on. A line the far side stopped
    /// with port 0 does not count: a share needs a new one.
    pub fn share_line(&self) -> Option<RtpTransceiver> {
        self.lines
            .as_ref()
            .and_then(|lines| lines.share.clone())
            .filter(|share| share.direction() != RtpTransceiverDirection::Stopped)
    }

    pub fn has_share_line(&self) -> bool {
        self.share_line().is_some()
    }

    /// Only retire a rolled-back line once the caller's line owns a negotiated
    /// slot. Otherwise libwebrtc can bind the next offer to the stopped line.
    pub fn replace_unbound_share(&mut self, line: RtpTransceiver) -> Result<()> {
        let Some(kept) = self.share_line().filter(|line| line.mid().is_none()) else {
            return Ok(());
        };
        kept.stop()
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        self.add_share_line(line.clone(), None)?;
        self.share_parameters_pending = self.share_live()
            && !Self::begin_share_on(
                &line,
                &self.screen.track,
                self.effective_share_fps_limit(),
                !self.share_paused,
            )?;
        Ok(())
    }

    pub fn add_share_line(
        &mut self,
        share: RtpTransceiver,
        camera: Option<RtpTransceiver>,
    ) -> Result<()> {
        match (self.lines.as_mut(), camera) {
            (Some(lines), _) => lines.share = Some(share),
            (None, Some(camera)) => {
                self.lines = Some(VideoLines {
                    camera,
                    share: Some(share),
                })
            }
            (None, None) => return Err(Error::Webrtc("no video line negotiated".into())),
        }
        Ok(())
    }

    /// Drops a sharing line Teams refused with port 0. A line whose offer was
    /// rolled back stays: libwebrtc hands its m-line to it again, so a new one
    /// would never be negotiated.
    pub fn forget_stopped_share_line(&mut self) {
        let stopped = self
            .lines
            .as_ref()
            .and_then(|lines| lines.share.as_ref())
            .is_some_and(|share| share.direction() == RtpTransceiverDirection::Stopped);
        if stopped && let Some(lines) = self.lines.as_mut() {
            lines.share = None;
            self.share_parameters_pending = false;
        }
    }

    /// Permanently stops the current sharing transceiver so the next offer
    /// rejects that m-line (`m=video 0`), matching how Teams ends direct 1:1 shares.
    pub fn stop_share_line(&mut self) -> Option<String> {
        let share = self.share_line()?;
        let mid = share.mid();
        let _ = share.stop();
        self.forget_stopped_share_line();
        mid
    }

    /// When a negotiated share line is no longer sending (`RecvOnly` or
    /// `Inactive`), detach our screen track and align its desired direction to
    /// `RecvOnly` so follow-up `recvonly` offers answer `inactive` (preventing
    /// ping-pong) while future `sendonly` offers from the peer still answer
    /// `recvonly` (e.g. after a remote hold).
    pub fn align_non_sending_share_line(&mut self) {
        if self.share_live() {
            return;
        }
        let Some(share) = self.share_line() else {
            return;
        };
        if !matches!(
            share.current_direction(),
            Some(RtpTransceiverDirection::RecvOnly | RtpTransceiverDirection::Inactive)
        ) {
            return;
        }
        let _ = share.sender().set_track(None);
        if share.direction() != RtpTransceiverDirection::RecvOnly {
            let _ = share.set_direction(RtpTransceiverDirection::RecvOnly);
        }
        self.share_parameters_pending = false;
    }

    pub fn share_sending(&self) -> bool {
        self.lines
            .as_ref()
            .and_then(|lines| lines.share.as_ref())
            .is_some_and(line_sends)
    }

    pub fn is_available(&self) -> bool {
        self.mode != VideoMode::Off
    }

    pub fn camera_on(&self) -> bool {
        self.camera.capture.is_some() && !self.camera_preview
    }

    pub fn camera_previewing(&self) -> bool {
        self.camera.capture.is_some() && self.camera_preview
    }

    pub fn sharing(&self) -> bool {
        self.screen.capture.is_some()
    }

    /// Which capture runs. A command of an earlier one comes too late.
    pub(crate) fn share_generation(&self) -> u64 {
        self.share_generation.load(Ordering::SeqCst)
    }

    pub fn portal_is_open(&self) -> bool {
        self.portal_armed
    }

    pub fn portal_is_open_for(&self, generation: u64) -> bool {
        self.portal_armed && self.portal_generation == generation
    }

    /// The system picker is open, or its pick is bound but `start_share` has
    /// not put it on the line yet.
    pub fn portal_awaiting_start(&self) -> bool {
        self.portal_armed || self.portal_keep
    }

    /// A pick is bound to the capture but `start_share` has not put it on
    /// the line. An open picker without a pick does not count: a new share
    /// click may reopen it.
    pub fn pick_waiting_for_line(&self) -> bool {
        self.portal_keep
    }

    /// Stops a picker that is open, or a pick that never reached the line.
    /// Returns whether there was one.
    pub fn drop_unstarted_portal(&mut self) -> bool {
        if !self.portal_awaiting_start() {
            return false;
        }
        self.stop_share();
        true
    }

    /// What `open_portal` leaves behind while the picker is open, without
    /// opening the system picker.
    #[cfg(test)]
    pub(crate) fn arm_portal_for_test(&mut self) {
        self.portal_generation = self.portal_generation.wrapping_add(1);
        self.portal_armed = true;
        self.screen.capture = Some(Capture::Task(spawn_pattern(
            self.screen_sink(),
            PatternKind::Screen,
            None,
        )));
    }

    #[cfg(test)]
    pub(crate) fn start_portal_share_for_test(&mut self) {
        self.portal_armed = false;
    }

    /// A share the far side may be told about in offers and answers. An open
    /// picker already holds the capture, so `sharing()` alone is too early.
    pub fn share_live(&self) -> bool {
        self.sharing() && !self.portal_awaiting_start()
    }

    pub fn set_lines(&mut self, lines: VideoLines) -> Result<()> {
        self.clear_lines();
        if self.camera_on() {
            Self::begin_sending_on(
                &lines.camera,
                &self.camera.track,
                self.camera_cap_for_begin(),
            )?;
        }
        if self.share_live()
            && let Some(share) = &lines.share
        {
            self.share_parameters_pending = !Self::begin_share_on(
                share,
                &self.screen.track,
                self.effective_share_fps_limit(),
                !self.share_paused,
            )?;
        }
        self.lines = Some(lines);
        self.record_refreshed_send_limits();
        Ok(())
    }

    /// `begin_sending` switched every layer on; the limits say which of them may run.
    fn limit_camera_again(&mut self) {
        if let Some(requested) = &mut self.camera.requested {
            requested.applied_for = None;
        }
        self.record_refreshed_send_limits();
    }

    fn camera_cap_for_begin(&self) -> BitrateCap {
        if self.camera.requested.is_none() {
            BitrateCap::Set(self.camera_bitrate_cap)
        } else {
            BitrateCap::Preserve
        }
    }

    fn ensure_send_direction(transceiver: &RtpTransceiver) -> Result<()> {
        match transceiver.direction() {
            RtpTransceiverDirection::SendRecv | RtpTransceiverDirection::SendOnly => Ok(()),
            RtpTransceiverDirection::RecvOnly | RtpTransceiverDirection::Inactive => transceiver
                .set_direction(RtpTransceiverDirection::SendRecv)
                .map_err(|error| Error::Webrtc(error.to_string())),
            RtpTransceiverDirection::Stopped => Err(Error::Webrtc("video line is stopped".into())),
        }
    }

    fn begin_sending_on(
        transceiver: &RtpTransceiver,
        track: &RtcVideoTrack,
        bitrate_cap: BitrateCap,
    ) -> Result<()> {
        Self::ensure_send_direction(transceiver)?;
        Self::begin_sending(&transceiver.sender(), track, bitrate_cap)
    }

    /// False when the sender takes its parameters only after the next offer.
    fn begin_share_on(
        transceiver: &RtpTransceiver,
        track: &RtcVideoTrack,
        framerate_limit: f64,
        active: bool,
    ) -> Result<bool> {
        let sender = transceiver.sender();
        prefer_share_encoder(&sender);
        // Configure share parameters before attaching the track so the first
        // frame never encodes under another degradation preference.
        let configured = match Self::set_share_parameters(&sender, framerate_limit, Some(active)) {
            Ok(()) => true,
            Err(error) if error.error_type == RtcErrorType::InvalidState => false,
            Err(error) => return Err(Error::Webrtc(error.to_string())),
        };
        // A paused share whose pause was refused gets its track with the parameters.
        let track = (configured || active).then(|| MediaStreamTrack::Video(track.clone()));
        sender
            .set_track(track)
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        if let Err(error) = Self::ensure_send_direction(transceiver) {
            let _ = sender.set_track(None);
            return Err(error);
        }
        Ok(configured)
    }

    /// Pauses or continues sending the screen. Line and capture stay, because libwebrtc does not
    /// restart a send stream that a negotiation stopped and a new capture would need a new pick.
    /// Returns whether a live share changed.
    pub fn set_share_paused(&mut self, paused: bool) -> Result<bool> {
        if self.share_paused == paused {
            return Ok(false);
        }
        self.share_paused = paused;
        self.share_continue_refused = false;
        let live = self.share_live();
        // With the picker open for another source the old one is not live, but its track is still
        // on the line and would send what the picker brings.
        let Some(share) = self.share_line().filter(|_| live || paused) else {
            return Ok(false);
        };
        let set = Self::apply_share_parameters(
            &share.sender(),
            self.effective_share_fps_limit(),
            Some(!paused),
        );
        if let Err(error) = set {
            self.share_parameters_pending = true;
            // Applied after the next offer, like the other parameters of the share. Until then
            // only a line without the track sends nothing.
            if paused {
                let _ = share.sender().set_track(None);
            } else {
                self.share_continue_refused = true;
                self.attach_screen(&share.sender())?;
            }
            return Err(error);
        }
        if !paused {
            self.attach_screen(&share.sender())?;
            self.renew_share_limits();
        }
        Ok(live)
    }

    /// Keeps the others on the last picture. Returns whether that changed a live share.
    pub fn freeze_share(&mut self, frozen: bool) -> bool {
        if !self.share_live() {
            return false;
        }
        let mut freeze = lock(&self.share_freeze);
        freeze.repeated = None;
        std::mem::replace(&mut freeze.frozen, frozen) != frozen
    }

    pub fn share_frozen(&self) -> bool {
        self.share_live() && lock(&self.share_freeze).frozen
    }

    pub fn repeat_frozen_share(&self) {
        let mut freeze = lock(&self.share_freeze);
        let due = freeze
            .repeated
            .is_none_or(|repeated| repeated.elapsed() >= PAUSED_SHARE_REPEAT);
        if !freeze.frozen || !due {
            return;
        }
        freeze.repeated = Some(Instant::now());
        freeze.last = freeze.last.take().map(|last| match last {
            ScreenFrame::I420(buffer) => {
                let frame = frame_of_now(buffer);
                self.screen.source.capture_frame(&frame);
                ScreenFrame::I420(frame.buffer)
            }
            #[cfg(target_os = "linux")]
            ScreenFrame::Native(buffer) => {
                let frame = frame_of_now(buffer);
                self.screen.source.capture_frame(&frame);
                ScreenFrame::Native(frame.buffer)
            }
        });
    }

    /// Every layer is on after a pause, so the limits have to go on again.
    fn renew_share_limits(&mut self) {
        if let Some(requested) = self.screen.requested.as_mut() {
            requested.applied_for = None;
        }
        self.record_refreshed_send_limits();
    }

    /// The second and last try after a refused continue. Returns whether it was needed and worked.
    pub fn retry_share_continue(&mut self) -> Result<bool> {
        if !std::mem::take(&mut self.share_continue_refused) || !self.share_live() {
            return Ok(false);
        }
        // With the pause refused as well, the line never stopped, or an offer has started it since.
        let sending = self.share_line().is_none_or(|share| {
            let encodings = share.sender().parameters().encodings;
            encodings.iter().any(|encoding| encoding.active)
        });
        if sending {
            return Ok(false);
        }
        self.share_parameters_pending = true;
        self.apply_pending_share_parameters()?;
        self.renew_share_limits();
        Ok(true)
    }

    /// A rolled-back offer that goes out again (glare) must bring the share
    /// parameters back too.
    pub fn share_offer_rolled_back(&mut self) {
        self.share_parameters_pending |= self.share_live();
    }

    /// Applies share parameters libwebrtc refused until our next offer was
    /// set. Call it right after that offer, before the answer starts sending.
    pub fn apply_pending_share_parameters(&mut self) -> Result<()> {
        if !self.share_parameters_pending {
            return Ok(());
        }
        let Some(share) = self.share_line() else {
            self.share_parameters_pending = false;
            return Ok(());
        };
        if self.share_live() {
            let set = Self::apply_share_parameters(
                &share.sender(),
                self.effective_share_fps_limit(),
                Some(!self.share_paused),
            );
            if set.is_err() && self.share_paused {
                let _ = share.sender().set_track(None);
            }
            set?;
            self.attach_screen(&share.sender())?;
        } else {
            Self::set_active(&share.sender(), false)?;
        }
        self.share_parameters_pending = false;
        Ok(())
    }

    /// Puts the screen back on a line that a refused pause took it from.
    fn attach_screen(&self, sender: &RtpSender) -> Result<()> {
        sender
            .set_track(Some(MediaStreamTrack::Video(self.screen.track.clone())))
            .map_err(|error| Error::Webrtc(error.to_string()))
    }

    fn begin_sending(
        sender: &RtpSender,
        track: &RtcVideoTrack,
        bitrate_cap: BitrateCap,
    ) -> Result<()> {
        sender
            .set_track(Some(MediaStreamTrack::Video(track.clone())))
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        // Prefer dropping resolution over framerate when the uplink is tight.
        let mut parameters = sender.parameters();
        parameters.set_degradation_preference(DegradationPreference::MaintainFramerate);
        if let BitrateCap::Set(cap) = bitrate_cap {
            for encoding in &mut parameters.encodings {
                encoding.max_bitrate = cap;
            }
        }
        sender
            .set_parameters(parameters)
            .map_err(|error| Error::Webrtc(error.to_string()))?;
        Self::set_active(sender, true)
    }

    pub fn camera_bitrate_cap(&self) -> Option<u64> {
        self.camera_bitrate_cap
    }

    pub fn cap_camera_bitrate(&mut self, cap: Option<u64>) -> Result<()> {
        if self.camera_bitrate_cap == cap {
            return Ok(());
        }
        let previous = self.camera_bitrate_cap;
        self.camera_bitrate_cap = cap;
        if let Some(limits) = self
            .camera
            .requested
            .as_ref()
            .map(|requested| requested.limits.clone())
        {
            if let Err(error) = self.apply_send_limit(SendSource::Camera, &limits) {
                self.camera_bitrate_cap = previous;
                return Err(error);
            }
            return Ok(());
        }
        let Some(sender) = self
            .sender_of(SendSource::Camera)
            .filter(|_| self.camera_on())
        else {
            return Ok(());
        };
        let mut parameters = sender.parameters();
        for encoding in &mut parameters.encodings {
            encoding.max_bitrate = cap;
        }
        if let Err(error) = sender
            .set_parameters(parameters)
            .map_err(|error| Error::Webrtc(error.to_string()))
        {
            self.camera_bitrate_cap = previous;
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn set_sender_active(sender: &RtpSender, active: bool) -> Result<()> {
        let mut parameters = sender.parameters();
        for encoding in &mut parameters.encodings {
            encoding.active = active;
        }
        sender
            .set_parameters(parameters)
            .map_err(|error| Error::Webrtc(error.to_string()))
    }

    fn set_active(sender: &RtpSender, active: bool) -> Result<()> {
        Self::set_sender_active(sender, active)
    }

    fn camera_sink(&self) -> LocalSink {
        LocalSink::new(
            self.camera.source.clone(),
            Some((self.hub.clone(), VideoKey::LocalCamera)),
        )
        .mirrored_by(self.blur.clone())
        .reporting_size(self.camera.frame_size.clone())
    }

    /// Local share frames go to the encoder; only pattern/test mode publishes
    /// unused `VideoKey::LocalScreen` self-view pictures so real sharing avoids
    /// 1080p `I420ToARGB` churn and preserves zero-copy DMA-BUF delivery.
    fn screen_sink(&mut self) -> LocalSink {
        self.share_freeze = Arc::default();
        let self_view =
            (self.mode == VideoMode::Pattern).then(|| (self.hub.clone(), VideoKey::LocalScreen));
        LocalSink::new(self.screen.source.clone(), self_view)
            .with_presenter(self.blur.clone())
            .reporting_size(self.screen.frame_size.clone())
            .frozen_by(self.share_freeze.clone())
    }

    /// A capture thread that was replaced meanwhile must not switch off its successor.
    fn report_failure(
        &self,
        notice_key: &'static str,
        generation: &Arc<AtomicU64>,
        switch_off: fn(u64) -> CallCommand,
    ) -> impl FnOnce(String) + Send + 'static {
        let report = self.report_end(notice_key, generation, switch_off);
        move |reason| report(Some(reason))
    }

    /// Like `report_failure`, but `None` switches off without a notice: the
    /// user ended it outside the app.
    fn report_end(
        &self,
        notice_key: &'static str,
        generation: &Arc<AtomicU64>,
        switch_off: fn(u64) -> CallCommand,
    ) -> impl FnOnce(Option<String>) + Send + 'static {
        let updates = self.updates.clone();
        let commands = self.commands.clone();
        let started = generation.fetch_add(1, Ordering::SeqCst) + 1;
        let generation = generation.clone();
        move |reason| {
            if let Some(reason) = reason {
                let _ = updates.send(CallUpdate::Notice(notice_with_detail(notice_key, reason)));
            }
            if generation.load(Ordering::SeqCst) == started
                && let Some(commands) = commands
            {
                let _ = commands.send(switch_off(started));
            }
        }
    }

    // Quality changes and hold/resume can reopen capture before the user
    // chooses another camera. Keep the preview binding across those opens.
    pub(crate) fn bind_preview_camera(&mut self, binding: CameraBinding) {
        self.preview_binding = Some(binding);
    }

    pub(crate) fn release_preview_camera(&mut self) {
        self.preview_binding = None;
    }

    fn camera_selection(&self, choice: &DeviceChoice) -> CameraSelection {
        match &self.preview_binding {
            Some(binding) => CameraSelection::Bound(binding.clone()),
            None => choice.into(),
        }
    }

    pub fn preview_camera(&mut self, choice: &DeviceChoice) -> Result<()> {
        if !self.is_available() {
            return Err(Error::Webrtc("video is switched off".into()));
        }
        self.blur.set_sent_camera(None);
        self.camera.capture = None;
        self.camera.capture = Some(self.capture_camera(choice)?);
        self.camera_preview = true;
        Ok(())
    }

    /// Goes on with the join preview's camera, effects included. Returns the background picture
    /// it already shows. A camera that failed meanwhile or runs in another quality is closed.
    pub(crate) fn take_over_camera(
        &mut self,
        camera: RunningCamera,
        choice: &DeviceChoice,
    ) -> Option<std::path::PathBuf> {
        if self.mode != VideoMode::Platform || camera.quality != self.quality || camera.failed() {
            return None;
        }
        let own_blur = std::mem::replace(&mut self.blur, camera.blur.clone());
        let own_stats = std::mem::replace(&mut self.camera_stats, camera.stats.clone());
        let background = camera.background.clone();
        self.hub.reset_camera_key();
        self.camera_target = Arc::default();
        let mut sink = self.camera_sink();
        let sink_closed = sink.closed.clone();
        let failed = self.camera_failure();
        let Some(taken) = camera.take_over(move |buffer| sink.push(buffer), failed) else {
            self.blur = own_blur;
            self.camera_stats = own_stats;
            return None;
        };
        if let Some(check) = taken.check {
            self.camera_checked(choice.clone(), self.camera_target.clone())(check);
        }
        if let Some(timeline) = &self.timeline {
            timeline.record(
                "camera capture",
                format!("from the preview, {}", taken.label),
            );
        }
        self.camera_started(sink_closed, &taken.capture);
        self.camera.capture = Some(taken.capture);
        self.camera_preview = true;
        background
    }

    pub fn start_camera(&mut self, choice: &DeviceChoice) -> Result<()> {
        if self.lines.is_none() {
            return Err(Error::Webrtc("no video line negotiated".into()));
        }
        if !self.is_available() {
            return Err(Error::Webrtc("video is switched off".into()));
        }
        if !self.camera_previewing() {
            self.camera.capture = None;
            self.camera.capture = Some(self.capture_camera(choice)?);
        }
        let lines = self.lines.as_ref().expect("checked above");
        Self::begin_sending_on(
            &lines.camera,
            &self.camera.track,
            self.camera_cap_for_begin(),
        )?;
        self.camera_preview = false;
        self.blur
            .set_sent_camera(Some(self.camera_sink_closed.clone()));
        self.limit_camera_again();
        Ok(())
    }

    pub fn camera_capture_summary(&self) -> Option<String> {
        let mut line = self.camera_stats.summary()?;
        if let Some(steps) = self.blur.take_steps_summary() {
            line.push_str(&steps);
        } else if self.blur.enabled() {
            line.push_str(if self.blur.composed_on_gpu() {
                " effects compose=gpu"
            } else {
                " effects compose=cpu"
            });
        }
        Some(line)
    }

    /// The camera the running capture resolved to, once it listed the
    /// cameras. `None` without a platform camera capture.
    fn running_camera(&self) -> Option<DeviceChoice> {
        if self.mode != VideoMode::Platform || self.camera.capture.is_none() {
            return None;
        }
        self.camera_target
            .lock()
            .ok()
            .and_then(|target| target.clone())
    }

    /// Stands for a platform camera capture that resolved to `target`,
    /// without opening a camera.
    #[cfg(test)]
    pub(crate) fn fake_running_camera(&mut self, target: DeviceChoice) {
        self.camera.capture = Some(Capture::Task(tokio::spawn(async {})));
        self.camera_target = Arc::new(std::sync::Mutex::new(Some(target)));
    }

    fn running_dshow_default_key(&self) -> Option<String> {
        if self.running_camera() != Some(DeviceChoice::SystemDefault) {
            return None;
        }
        self.hub
            .camera_key()
            .filter(|key| crate::camera_dshow::is_dshow_key(key))
    }

    /// Whether `keeps_camera_for` needs the camera list to decide on a
    /// pick of `wanted`: a camera other than the default while a camera
    /// runs, or the default when it fell back to a DirectShow source so a
    /// newly available Media Foundation camera can take over. Listing opens
    /// every /dev/video* node on Linux, so the caller lists off its own thread.
    pub fn camera_list_needed_for(&self, wanted: &DeviceChoice) -> bool {
        (matches!(wanted, DeviceChoice::Device(_)) && self.running_camera().is_some())
            || (matches!(wanted, DeviceChoice::SystemDefault)
                && self.running_dshow_default_key().is_some())
    }

    /// Whether picking `wanted` can leave the running camera alone: it
    /// resolves to the camera that runs, e.g. a missing camera while the
    /// default camera runs. `cameras` is the list the caller fetched when
    /// `camera_list_needed_for` asked for it, else empty. The pick is then
    /// reported as if the capture had restarted.
    pub fn keeps_camera_for(&self, wanted: &DeviceChoice, cameras: Vec<CameraDevice>) -> bool {
        self.keeps_camera_for_inventory(wanted, CameraInventory::from_cameras(cameras))
    }

    /// Status-aware counterpart to [`keeps_camera_for`] so partial discovery
    /// failures neither mark a saved camera missing nor restart a running
    /// DirectShow default without an established replacement.
    pub fn keeps_camera_for_inventory(
        &self,
        wanted: &DeviceChoice,
        inventory: CameraInventory,
    ) -> bool {
        let Some(running) = self.running_camera() else {
            return false;
        };
        let resolved = resolved_choice_for_inventory(&inventory, wanted);
        if running != resolved {
            return false;
        }
        if resolved == DeviceChoice::SystemDefault
            && let Some(running_key) = self.running_dshow_default_key()
            && let Some(replacement_key) = default_camera_key_for_inventory(&inventory)
            && !replacement_key.eq_ignore_ascii_case(&running_key)
        {
            return false;
        }
        let saved_missing = resolved != *wanted;
        let cameras = if inventory.media_foundation_ok && inventory.directshow_ok {
            inventory.cameras
        } else {
            Vec::new()
        };
        self.camera_checked(wanted.clone(), Arc::default())(CameraCheck {
            capture_key: None,
            saved_missing,
            cameras,
        });
        true
    }

    /// What a capture does with the check before its open: note the camera
    /// it resolved to in `target`, and report a missing saved camera once
    /// per change. The camera list it saw goes to the camera menu, so the
    /// menu ticks the camera that runs: the default camera for a missing
    /// one, and a camera that is back once it is found again.
    fn camera_checked(
        &self,
        choice: DeviceChoice,
        target: Arc<Mutex<Option<DeviceChoice>>>,
    ) -> impl FnOnce(CameraCheck) + Send + 'static {
        let timeline = self.timeline.clone();
        let reported = self.missing_camera_reported.clone();
        let updates = self.updates.clone();
        let hub = self.hub.clone();
        let generation = hub.camera_generation();
        move |check| {
            hub.publish_camera_check(generation, check.capture_key, || {
                if let Ok(mut target) = target.lock() {
                    *target = Some(if check.saved_missing {
                        DeviceChoice::SystemDefault
                    } else {
                        choice.clone()
                    });
                }
                record_missing_camera(timeline.as_ref(), &reported, &choice, check.saved_missing);
                if !check.cameras.is_empty() {
                    let _ = updates.send(CallUpdate::Cameras(check.cameras));
                }
            });
        }
    }

    fn capture_camera(&mut self, choice: &DeviceChoice) -> Result<Capture> {
        self.hub.reset_camera_key();
        self.camera_target = Arc::default();
        let mut sink = self.camera_sink();
        let sink_closed = sink.closed.clone();
        let capture = match self.mode {
            VideoMode::Pattern => Capture::Task(spawn_pattern(
                sink,
                PatternKind::Camera,
                Some(self.blur.clone()),
            )),
            _ => {
                let timeline = self.timeline.clone();
                let failed = self.camera_failure();
                let checked = self.camera_checked(choice.clone(), self.camera_target.clone());
                start_camera(
                    self.camera_selection(choice),
                    self.quality,
                    self.blur.clone(),
                    self.camera_stats.clone(),
                    move |label| {
                        if let Some(timeline) = timeline {
                            timeline.record("camera capture", label);
                        } else {
                            eprintln!("calls: camera capture {label}");
                        }
                    },
                    move |buffer| sink.push(buffer),
                    failed,
                    checked,
                )?
            }
        };
        self.camera_started(sink_closed, &capture);
        Ok(capture)
    }

    /// A capture thread that cannot open its camera reports it in the call
    /// timeline, clears the capture stats and switches the camera off.
    /// Only the newest capture thread may clear the stats.
    fn camera_failure(&self) -> impl FnOnce(String) + Send + 'static {
        let failed = self.report_failure(CAMERA_STOPPED_NOTICE, &self.camera_generation, |_| {
            CallCommand::SetCamera(false)
        });
        let started = self.camera_generation.load(Ordering::SeqCst);
        let generation = self.camera_generation.clone();
        let stats = self.camera_stats.clone();
        let timeline = self.timeline.clone();
        move |reason| {
            record_camera_failure(timeline.as_ref(), &reason);
            if generation.load(Ordering::SeqCst) == started {
                stats.reset();
            }
            failed(reason);
        }
    }

    /// The camera could not be switched: stop it and forget its stats.
    pub fn camera_failed(&mut self, reason: &str) {
        record_camera_failure(self.timeline.as_ref(), reason);
        self.stop_camera();
        self.camera_stats.reset();
    }

    /// Restart capture with the current quality if the camera is already running.
    pub fn refresh_camera_capture(&mut self, choice: &DeviceChoice) -> Result<()> {
        if self.camera.capture.is_none() {
            return Ok(());
        }
        let preview = self.camera_preview;
        self.camera.capture = None;
        self.camera.capture = Some(self.capture_camera(choice)?);
        self.camera_preview = preview;
        if !preview {
            self.blur
                .set_sent_camera(Some(self.camera_sink_closed.clone()));
            if let Some(lines) = self.lines.as_ref() {
                Self::begin_sending_on(
                    &lines.camera,
                    &self.camera.track,
                    self.camera_cap_for_begin(),
                )?;
                self.limit_camera_again();
            }
        }
        Ok(())
    }

    pub fn stop_camera(&mut self) {
        self.camera_generation.fetch_add(1, Ordering::SeqCst);
        self.camera_preview = false;
        self.camera.capture = None;
        self.hub.reset_camera_key();
        self.blur.set_sent_camera(None);
        self.blur.set_cutout(None);
        if let Some(lines) = &self.lines
            && lines.camera.direction() != RtpTransceiverDirection::Stopped
        {
            let _ = Self::set_active(&lines.camera.sender(), false);
        }
    }

    pub fn accept_portal(&mut self, generation: u64) -> bool {
        if self.portal_armed && self.portal_generation == generation {
            self.portal_armed = false;
            self.portal_keep = true;
            self.portal_bound = true;
            true
        } else {
            false
        }
    }

    pub fn open_portal(
        &mut self,
        kind: ShareKind,
        commands: UnboundedSender<CallCommand>,
    ) -> Result<()> {
        if !self.is_available() {
            return Err(Error::Webrtc("video is switched off".into()));
        }
        if self.mode == VideoMode::Pattern {
            let source = ShareSource {
                id: if kind == ShareKind::Screen { 1 } else { 2 },
                kind,
                title: if kind == ShareKind::Screen {
                    "Test screen"
                } else {
                    "Test window"
                }
                .into(),
                camera: None,
            };
            let _ = commands.send(CallCommand::StartShare(source));
            return Ok(());
        }
        self.portal_generation = self.portal_generation.wrapping_add(1);
        let generation = self.portal_generation;
        self.portal_armed = false;
        self.portal_keep = false;
        self.portal_bound = false;
        self.screen.capture = None;
        let mut sink = self.screen_sink();
        let sink_closed = sink.closed.clone();
        let updates = self.updates.clone();
        // `stop_share` moves the generation on, so only an end the app did not
        // ask for switches the share off.
        let ended = self.report_end(
            SCREEN_SHARE_STOPPED_NOTICE,
            &self.share_generation,
            CallCommand::ShareLost,
        );
        let capture = start_portal_capture_frames(
            kind,
            self.share_fps.clone(),
            move |frame| sink.push_screen(frame),
            move |follow| match follow {
                PortalFollowUp::Share(source) => {
                    let _ = commands.send(CallCommand::FinishPortalShare { source, generation });
                }
                PortalFollowUp::Quiet => {
                    let _ = commands.send(CallCommand::AbandonPortalShare { generation });
                }
                PortalFollowUp::Notice(text) => {
                    let _ = updates.send(CallUpdate::Notice(text.to_owned()));
                    let _ = commands.send(CallCommand::AbandonPortalShare { generation });
                }
            },
            ended,
        )?;
        self.portal_armed = true;
        self.screen_started(sink_closed, &capture);
        self.screen.capture = Some(capture);
        Ok(())
    }

    pub fn start_share(&mut self, source: &ShareSource) -> Result<()> {
        let lines = self
            .lines
            .as_ref()
            .ok_or_else(|| Error::Webrtc("no video line negotiated".into()))?;
        let share = lines
            .share
            .clone()
            .ok_or_else(|| Error::Webrtc("sharing needs a meeting".into()))?;
        if !self.is_available() {
            return Err(Error::Webrtc("video is switched off".into()));
        }
        let keep = self.portal_keep || self.portal_bound;
        if !keep {
            self.portal_armed = false;
            self.portal_generation = self.portal_generation.wrapping_add(1);
            self.screen.capture = None;
            let mut sink = self.screen_sink();
            let sink_closed = sink.closed.clone();
            let timeline = self.timeline.clone();
            let capture = match self.mode {
                VideoMode::Pattern => Capture::Task(spawn_pattern(sink, PatternKind::Screen, None)),
                _ => start_screen_capture_frames(
                    source.clone(),
                    self.share_fps.clone(),
                    move |frame| sink.push_screen(frame),
                    move |line| {
                        if let Some(timeline) = &timeline {
                            timeline.record("share capture", line);
                        }
                    },
                    self.report_end(
                        SCREEN_SHARE_STOPPED_NOTICE,
                        &self.share_generation,
                        CallCommand::ShareLost,
                    ),
                )?,
            };
            self.screen_started(sink_closed, &capture);
            self.screen.capture = Some(capture);
        }
        match Self::begin_share_on(
            &share,
            &self.screen.track,
            self.effective_share_fps_limit(),
            !self.share_paused,
        ) {
            Ok(configured) => self.share_parameters_pending = !configured,
            Err(error) => {
                // A capture started here has no Stop button yet. Stop it so a
                // later offer cannot send it. A pick stays for the caller.
                if !keep {
                    self.stop_share();
                }
                return Err(error);
            }
        }
        // Only a pick on the line is done waiting. On a send failure the pick
        // must still count as waiting so the caller stops its capture.
        self.portal_keep = false;
        self.record_refreshed_send_limits();
        Ok(())
    }

    fn camera_started(&mut self, sink_closed: Arc<AtomicBool>, capture: &Capture) {
        self.camera_sink_closed = sink_closed.clone();
        if let Some(urgent) = &self.urgent {
            urgent.camera_started(FrameStop {
                sink_closed,
                thread_stop: capture.stop_flag(),
            });
        }
    }

    fn screen_started(&self, sink_closed: Arc<AtomicBool>, capture: &Capture) {
        if let Some(urgent) = &self.urgent {
            urgent.screen_started(FrameStop {
                sink_closed,
                thread_stop: capture.stop_flag(),
            });
        }
    }

    pub fn stop_share(&mut self) {
        self.share_generation.fetch_add(1, Ordering::SeqCst);
        self.portal_generation = self.portal_generation.wrapping_add(1);
        self.portal_armed = false;
        self.portal_keep = false;
        self.portal_bound = false;
        self.screen.capture = None;
        self.share_freeze = Arc::default();
        self.share_continue_refused = false;
        self.hub.forget(&VideoKey::LocalScreen);
        if let Some(share) = self.share_line() {
            self.share_parameters_pending = Self::set_active(&share.sender(), false).is_err();
        }
    }

    pub fn stop_all(&mut self) {
        self.stop_camera();
        self.stop_share();
    }
}

impl Drop for LocalVideo {
    fn drop(&mut self) {
        self.stop_all();
        self.clear_lines();
    }
}

pub(crate) const CAMERA_FAILED_EVENT: &str = "camera capture failed";

/// A saved camera that is not present opens the default camera, silently as
/// for microphones. The call report shows it once per change, without the
/// device name.
fn record_missing_camera(
    timeline: Option<&Timeline>,
    reported: &Mutex<Option<DeviceChoice>>,
    choice: &DeviceChoice,
    missing: bool,
) {
    let Ok(mut reported) = reported.lock() else {
        return;
    };
    if !missing_camera_changed(&mut reported, choice, missing) {
        return;
    }
    match timeline {
        Some(timeline) => timeline.record("camera device", MISSING_CAMERA_DETAIL),
        None => eprintln!("calls: camera device: {MISSING_CAMERA_DETAIL}"),
    }
}

fn record_camera_failure(timeline: Option<&Timeline>, reason: &str) {
    match timeline {
        Some(timeline) => timeline.record(CAMERA_FAILED_EVENT, reason),
        None => eprintln!("calls: {CAMERA_FAILED_EVENT}: {reason}"),
    }
}

pub fn line_sends(line: &RtpTransceiver) -> bool {
    matches!(
        line.current_direction(),
        Some(RtpTransceiverDirection::SendOnly | RtpTransceiverDirection::SendRecv)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use libwebrtc::MediaType;
    use libwebrtc::peer_connection_factory::RtcConfiguration;
    use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};

    #[test]
    fn the_missing_camera_line_names_no_device_and_comes_once_per_change() {
        let timeline = Timeline::new(false);
        let reported = std::sync::Mutex::new(None);
        let gone = DeviceChoice::Device("0x1100000046d0892".into());
        let lines = |timeline: &Timeline| {
            timeline
                .entries()
                .into_iter()
                .filter(|entry| entry.label == "camera device")
                .map(|entry| entry.detail)
                .collect::<Vec<_>>()
        };
        record_missing_camera(Some(&timeline), &reported, &gone, true);
        record_missing_camera(Some(&timeline), &reported, &gone, true);
        assert_eq!(
            lines(&timeline),
            ["saved camera not present, using the default camera"]
        );
        assert!(!lines(&timeline)[0].contains("0x1100000046d0892"));
        // Back, then gone again: a new line.
        record_missing_camera(Some(&timeline), &reported, &gone, false);
        record_missing_camera(Some(&timeline), &reported, &gone, true);
        assert_eq!(lines(&timeline).len(), 2);
    }

    #[tokio::test]
    async fn a_paused_share_repeats_its_last_picture_and_lets_no_newer_one_out() {
        use futures_util::StreamExt as _;
        use libwebrtc::video_stream::native::NativeVideoStream;

        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Platform,
            VideoHub::new(sender.clone()),
            sender,
        );
        assert!(!video.freeze_share(true), "nothing is shared yet");
        let mut frames = NativeVideoStream::new(video.share_track());
        let mut sink = video.screen_sink();
        video.screen.capture = Some(Capture::Task(tokio::spawn(std::future::pending())));
        let picture = |size| ScreenFrame::I420(I420Buffer::new(size, size));
        let mut next = async |wanted: u32| {
            tokio::time::timeout(Duration::from_secs(5), async {
                while frames.next().await.expect("frame").buffer.width() != wanted {}
            })
            .await
        };
        sink.push_screen(picture(64));
        next(64).await.expect("the live picture");

        assert!(video.freeze_share(true));
        assert!(!video.freeze_share(true), "paused already");
        sink.push_screen(picture(32));
        video.repeat_frozen_share();
        next(64).await.expect("the last picture again");
        sink.push_screen(picture(32));
        assert!(
            tokio::time::timeout(Duration::from_millis(300), next(32))
                .await
                .is_err(),
            "a picture of the pause went out"
        );

        assert!(video.freeze_share(false));
        sink.push_screen(picture(32));
        next(32).await.expect("live again");

        assert!(video.freeze_share(true));
        video.stop_share();
        assert!(!video.share_frozen(), "the next share starts unpaused");
    }

    #[tokio::test]
    async fn a_camera_check_sends_the_list_it_saw_and_notes_the_camera_that_runs() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Platform,
            VideoHub::new(sender.clone()),
            sender,
        );
        video.attach_timeline(Timeline::new(false));
        let gone = DeviceChoice::Device("0x1100000046d0892".into());
        let cameras = vec![crate::camera::CameraDevice {
            key: "0x8020000005ac8514".into(),
            name: "Camera".into(),
            dshow_alias: None,
        }];
        let target = Arc::default();
        video.camera_checked(gone.clone(), Arc::clone(&target))(CameraCheck {
            capture_key: Some(cameras[0].key.clone()),
            saved_missing: true,
            cameras: cameras.clone(),
        });
        assert_eq!(*target.lock().unwrap(), Some(DeviceChoice::SystemDefault));
        assert_eq!(video.hub.camera_key(), Some(cameras[0].key.clone()));
        let mut sent = Vec::new();
        while let Ok(update) = receiver.try_recv() {
            if let CallUpdate::Cameras(list) = update {
                sent.push(list);
            }
        }
        assert_eq!(sent, [cameras.clone()]);
        let present = DeviceChoice::Device("0x8020000005ac8514".into());
        video.camera_checked(present.clone(), Arc::clone(&target))(CameraCheck {
            capture_key: Some(cameras[0].key.clone()),
            saved_missing: false,
            cameras: cameras.clone(),
        });
        assert_eq!(*target.lock().unwrap(), Some(present.clone()));
        // A camera that is back sends the list too, so the menu ticks it
        // again instead of the default camera.
        let mut sent = Vec::new();
        while let Ok(update) = receiver.try_recv() {
            if let CallUpdate::Cameras(list) = update {
                sent.push(list);
            }
        }
        assert_eq!(sent, [cameras]);
        // An empty list says nothing about the cameras and is not sent.
        video.camera_checked(present, Arc::clone(&target))(CameraCheck {
            capture_key: None,
            saved_missing: false,
            cameras: Vec::new(),
        });
        assert!(receiver.try_recv().is_err(), "an empty list is not sent");
        assert_eq!(
            video.hub.camera_key().as_deref(),
            Some("0x8020000005ac8514")
        );
        video.stop_camera();
        assert_eq!(video.hub.camera_key(), None);
    }

    #[tokio::test]
    async fn an_open_or_unstarted_portal_pick_is_not_a_live_share() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(sender.clone()),
            sender,
        );
        // What `open_portal` leaves behind: the capture runs, the picker is open.
        video.portal_generation = 7;
        video.portal_armed = true;
        video.screen.capture = Some(Capture::Task(spawn_pattern(
            video.screen_sink(),
            PatternKind::Screen,
            None,
        )));
        assert!(video.sharing() && video.portal_awaiting_start());
        assert!(!video.share_live(), "an open picker is no share yet");
        assert!(video.accept_portal(7));
        assert!(video.portal_awaiting_start());
        assert!(!video.share_live(), "a pick waits for StartShare");
        video.portal_keep = false;
        assert!(video.share_live(), "a started portal share is live");
        video.stop_share();
        assert!(!video.sharing() && !video.share_live() && !video.portal_awaiting_start());
    }

    #[tokio::test]
    async fn dropping_an_unstarted_pick_stops_its_capture_and_leaves_others_alone() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(sender.clone()),
            sender,
        );
        assert!(!video.drop_unstarted_portal());
        video.arm_portal_for_test();
        assert!(video.drop_unstarted_portal());
        assert!(!video.sharing() && !video.portal_awaiting_start());
        video.arm_portal_for_test();
        assert!(video.accept_portal(video.portal_generation));
        assert!(video.drop_unstarted_portal(), "a bound pick is dropped too");
        assert!(!video.sharing());
    }

    #[tokio::test]
    async fn only_a_bound_pick_waits_for_the_line_and_reopening_drops_the_old_one() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(sender.clone()),
            sender,
        );
        video.arm_portal_for_test();
        let first = video.portal_generation;
        assert!(
            !video.pick_waiting_for_line(),
            "an open picker may be reopened"
        );
        // A second click reopens the picker; the first pick is stale.
        video.arm_portal_for_test();
        assert!(
            !video.accept_portal(first),
            "the old picker's pick is dropped"
        );
        assert!(!video.share_live());
        assert!(video.accept_portal(video.portal_generation));
        assert!(video.pick_waiting_for_line());
        assert!(!video.share_live());
        video.stop_share();
        assert!(!video.pick_waiting_for_line() && !video.sharing());
    }

    #[tokio::test]
    async fn a_pick_that_cannot_start_sending_still_waits_for_its_stop() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let line = |stream: &str| {
            peer.add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec![stream.into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("transceiver")
        };
        let camera = line("camera");
        let share = line("share");
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video
            .set_lines(VideoLines {
                camera,
                share: Some(share.clone()),
            })
            .expect("lines");
        video.arm_portal_for_test();
        assert!(video.accept_portal(video.portal_generation));
        // A stopped line refuses to send.
        share.stop().expect("stop line");
        let source = ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: "Test screen".into(),
            camera: None,
        };
        assert!(video.start_share(&source).is_err());
        assert!(
            video.pick_waiting_for_line(),
            "a pick that never reached the line must stay droppable"
        );
        assert!(video.drop_unstarted_portal());
        assert!(!video.sharing());
        peer.close();
    }

    #[tokio::test]
    async fn a_new_capture_that_cannot_start_sending_is_stopped() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let line = |stream: &str| {
            peer.add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec![stream.into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("transceiver")
        };
        let camera = line("camera");
        let share = line("share");
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video
            .set_lines(VideoLines {
                camera,
                share: Some(share.clone()),
            })
            .expect("lines");
        // A stopped line refuses to send.
        share.stop().expect("stop line");
        let source = ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: "Test screen".into(),
            camera: None,
        };
        assert!(video.start_share(&source).is_err());
        assert!(
            !video.sharing() && !video.share_live(),
            "a capture without a Stop button must not keep running"
        );
        peer.close();
    }

    #[tokio::test]
    async fn a_quality_restart_keeps_the_previews_default_until_an_explicit_pick() {
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &crate::devices::shared_factory(),
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        let binding = CameraBinding::for_capture("first-default".into()).unwrap();
        video.bind_preview_camera(binding.clone());
        let choice = DeviceChoice::SystemDefault;
        video.preview_camera(&choice).unwrap();
        video.refresh_camera_capture(&choice).unwrap();
        assert_eq!(
            video.camera_selection(&choice),
            CameraSelection::Bound(binding)
        );
        video.release_preview_camera();
        assert_eq!(
            video.camera_selection(&choice),
            CameraSelection::Saved(choice)
        );
    }

    fn platform_video(hub: &Arc<VideoHub>) -> LocalVideo {
        let (sender, _) = tokio::sync::mpsc::unbounded_channel();
        LocalVideo::new(
            &crate::devices::shared_factory(),
            VideoMode::Platform,
            hub.clone(),
            sender,
        )
    }

    #[tokio::test]
    async fn the_call_goes_on_with_the_previews_open_camera_and_switches_it_off() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(sender);
        let mut video = platform_video(&hub);
        let (updates, _updates) = tokio::sync::mpsc::unbounded_channel();
        let urgent = Urgent::new(updates);
        video.attach_urgent(urgent.clone());
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let note = closed.clone();
        let previewed = Arc::new(AtomicU64::new(0));
        let count = previewed.clone();
        let (device, mut camera) = crate::running_camera::FakeCamera::open(
            move || note.store(true, Ordering::SeqCst),
            move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            },
        );
        device.push();
        camera.detach();
        device.push();
        camera.background = Some("office.png".into());
        let shown = video.take_over_camera(camera, &DeviceChoice::SystemDefault);
        assert_eq!(shown, Some("office.png".into()));
        assert!(video.camera_previewing() && !closed.load(Ordering::SeqCst));
        device.push();
        assert_eq!(previewed.load(Ordering::SeqCst), 1);
        assert_eq!(hub.drain()[0].0, VideoKey::LocalCamera);
        // Camera off acts on the taken over camera before the call loop reads the command.
        let _queued = urgent.take(CallCommand::SetCamera(false));
        device.push();
        assert!(hub.drain().is_empty());
        video.stop_camera();
        assert!(closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_failed_camera_or_another_quality_closes_the_previews_camera() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(sender);
        for other_quality in [false, true] {
            let mut video = platform_video(&hub);
            let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let note = closed.clone();
            let (device, camera) = crate::running_camera::FakeCamera::open(
                move || note.store(true, Ordering::SeqCst),
                |_| {},
            );
            if other_quality {
                video.set_video_quality(VideoQuality::P1080);
            } else {
                device.fail();
            }
            video.take_over_camera(camera, &DeviceChoice::SystemDefault);
            assert!(!video.camera_previewing() && closed.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn a_running_camera_reopens_only_for_another_quality() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(sender.clone());
        let mut video = LocalVideo::new(
            &crate::devices::shared_factory(),
            VideoMode::Pattern,
            hub.clone(),
            sender,
        );
        let choice = DeviceChoice::SystemDefault;
        video.set_video_quality(VideoQuality::P1080);
        video.preview_camera(&choice).unwrap();
        let opened = hub.camera_generation();
        video
            .change_video_quality(VideoQuality::P1080, &choice)
            .unwrap();
        assert_eq!(hub.camera_generation(), opened);
        video
            .change_video_quality(VideoQuality::P720, &choice)
            .unwrap();
        assert_ne!(hub.camera_generation(), opened);
        assert!(video.camera_previewing());
    }

    #[tokio::test]
    async fn a_retired_sink_cannot_repopulate_the_replacement_self_view() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(sender.clone());
        let video = LocalVideo::new(
            &crate::devices::shared_factory(),
            VideoMode::Pattern,
            hub.clone(),
            sender,
        );
        let mut retired = video.camera_sink();
        hub.reset_camera_key();
        retired.push(I420Buffer::new(16, 16));
        assert!(hub.drain().is_empty());
        video.camera_sink().push(I420Buffer::new(16, 16));
        assert_eq!(hub.drain()[0].0, VideoKey::LocalCamera);
    }

    #[test]
    fn a_picture_that_comes_after_the_camera_went_off_stays_out_of_the_share() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_presenter_mode(PresenterMode::SideBySide);
        let late = || {
            let mut room = I420Buffer::new(64, 36);
            settings.set_cutout(crate::presenter_mode::Cutout::whole(&mut room).map(Arc::new));
            settings.cutout().is_some()
        };
        assert!(!late(), "a preview nobody else sees");
        let closed = Arc::new(AtomicBool::new(false));
        settings.set_sent_camera(Some(closed.clone()));
        assert!(late());
        closed.store(true, Ordering::SeqCst);
        assert!(!late(), "switched off, the call loop has not got to it");
        settings.set_sent_camera(None);
        assert!(!late());
    }

    #[tokio::test]
    async fn a_late_camera_check_cannot_replace_or_revive_the_live_key() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(sender.clone()),
            sender,
        );
        let choice = DeviceChoice::SystemDefault;
        let check = |key: &str| CameraCheck {
            capture_key: Some(key.into()),
            saved_missing: false,
            cameras: vec![CameraDevice {
                key: key.into(),
                name: "Camera".into(),
                dshow_alias: None,
            }],
        };
        video.preview_camera(&choice).unwrap();
        let old = video.camera_checked(choice.clone(), Arc::default());
        video.refresh_camera_capture(&choice).unwrap();
        video.camera_checked(choice.clone(), Arc::default())(check("new"));
        old(check("old"));
        assert_eq!(video.hub.camera_key().as_deref(), Some("new"));

        video.refresh_camera_capture(&choice).unwrap();
        let stopped = video.camera_checked(choice, Arc::default());
        video.stop_camera();
        stopped(check("stopped"));
        assert_eq!(video.hub.camera_key(), None);
        let menus: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok())
            .filter_map(|update| match update {
                CallUpdate::Cameras(list) => Some(list[0].key.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(menus, ["new"]);
    }

    #[tokio::test]
    async fn picking_default_restarts_when_directshow_fallback_can_move_to_media_foundation() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let hub = VideoHub::new(sender.clone());
        let mut video = LocalVideo::new(&factory, VideoMode::Platform, hub.clone(), sender);
        let dshow_key = "dshow:@device:sw:nvidia-broadcast";
        video.fake_running_camera(DeviceChoice::SystemDefault);
        let target = Arc::clone(&video.camera_target);
        video.camera_checked(DeviceChoice::SystemDefault, target)(CameraCheck {
            capture_key: Some(dshow_key.into()),
            saved_missing: false,
            cameras: vec![CameraDevice {
                key: dshow_key.into(),
                name: "Camera (NVIDIA Broadcast)".into(),
                dshow_alias: None,
            }],
        });

        assert!(video.camera_list_needed_for(&DeviceChoice::SystemDefault));
        // Still only the same DirectShow camera: keep running without restarting.
        assert!(video.keeps_camera_for(
            &DeviceChoice::SystemDefault,
            vec![CameraDevice {
                key: dshow_key.into(),
                name: "Camera (NVIDIA Broadcast)".into(),
                dshow_alias: None
            }],
        ));
        // A Media Foundation camera appeared first: restart so MF takes over Default.
        assert!(!video.keeps_camera_for(
            &DeviceChoice::SystemDefault,
            vec![
                CameraDevice {
                    key: r"\\?\usb#vid_0bda#{e5323777}\global".into(),
                    name: "USB Video Device".into(),
                    dshow_alias: None
                },
                CameraDevice {
                    key: dshow_key.into(),
                    name: "Camera (NVIDIA Broadcast)".into(),
                    dshow_alias: None
                },
            ],
        ));
        // If Media Foundation enumeration failed while DirectShow returned a
        // different camera first, keep the running DirectShow capture rather
        // than restarting without an established replacement default.
        assert!(video.keeps_camera_for_inventory(
            &DeviceChoice::SystemDefault,
            CameraInventory {
                cameras: vec![
                    CameraDevice {
                        key: "dshow:@device:sw:other-virtual".into(),
                        name: "Other Virtual Camera".into(),
                        dshow_alias: None
                    },
                    CameraDevice {
                        key: dshow_key.into(),
                        name: "Camera (NVIDIA Broadcast)".into(),
                        dshow_alias: None
                    },
                ],
                media_foundation_ok: false,
                directshow_ok: true,
                pipewire_ok: true,
            },
        ));
        // When both backends enumerate cleanly and another DirectShow camera is
        // now the default (MF confirmed empty), restart onto the new default.
        assert!(!video.keeps_camera_for_inventory(
            &DeviceChoice::SystemDefault,
            CameraInventory {
                cameras: vec![
                    CameraDevice {
                        key: "dshow:@device:sw:other-virtual".into(),
                        name: "Other Virtual Camera".into(),
                        dshow_alias: None
                    },
                    CameraDevice {
                        key: dshow_key.into(),
                        name: "Camera (NVIDIA Broadcast)".into(),
                        dshow_alias: None
                    },
                ],
                media_foundation_ok: true,
                directshow_ok: true,
                pipewire_ok: true,
            },
        ));
        // Applying a saved Media Foundation choice while MF enumeration failed
        // must restart to attempt that choice instead of keeping DirectShow.
        assert!(!video.keeps_camera_for_inventory(
            &DeviceChoice::Device(r"\\?\usb#vid_0bda#{e5323777}\global".into()),
            CameraInventory {
                cameras: vec![CameraDevice {
                    key: dshow_key.into(),
                    name: "Camera (NVIDIA Broadcast)".into(),
                    dshow_alias: None
                }],
                media_foundation_ok: false,
                directshow_ok: true,
                pipewire_ok: true,
            },
        ));
    }

    #[tokio::test]
    async fn a_camera_preview_runs_without_a_line_and_stops_cleanly() {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let factory = crate::devices::shared_factory();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(sender.clone()),
            sender,
        );
        video.preview_camera(&DeviceChoice::SystemDefault).unwrap();
        assert!(video.camera_previewing() && !video.camera_on());
        assert!(
            video.start_camera(&DeviceChoice::SystemDefault).is_err(),
            "sending needs a negotiated line"
        );
        assert!(video.camera_previewing());
        video.stop_camera();
        assert!(!video.camera_previewing() && !video.camera_on());
    }

    #[tokio::test]
    async fn a_camera_limit_that_arrived_while_off_is_applied_when_the_camera_starts() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let camera = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["camera".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("transceiver");
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video
            .set_lines(VideoLines {
                camera,
                share: None,
            })
            .expect("lines");
        let limit = |bitrate: u64| SendLimit {
            max_fs: Some(920),
            max_mbps: Some(13_800),
            max_fps: Some(15.0),
            max_bitrate: Some(bitrate),
            keyframe: false,
            rid: None,
            ssrc: None,
        };
        assert!(
            video
                .apply_send_limit(SendSource::Camera, &[limit(600_000)])
                .unwrap()
                .is_none()
        );
        assert!(
            video
                .apply_send_limit(SendSource::Camera, &[limit(100_000)])
                .unwrap()
                .is_none()
        );
        video
            .start_camera(&DeviceChoice::SystemDefault)
            .expect("camera");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let refreshed = video.refresh_send_limits();
        let bitrate = refreshed.iter().find_map(|(source, applied)| {
            (*source == SendSource::Camera)
                .then_some(applied)
                .and_then(|applied| {
                    applied.as_ref().ok().and_then(|plans| {
                        plans.as_ref().and_then(|plans| {
                            plans.first().and_then(|plan| {
                                plan.limits.as_ref().and_then(|limits| limits.max_bitrate)
                            })
                        })
                    })
                })
        });
        assert_eq!(bitrate, Some(100_000));
    }

    #[tokio::test]
    async fn clearing_a_sender_track_does_not_crash() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let transceiver = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["camera".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("transceiver");
        let (updates, _) = tokio::sync::mpsc::unbounded_channel();
        let video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        let sender = transceiver.sender();
        sender
            .set_track(Some(
                libwebrtc::media_stream_track::MediaStreamTrack::Video(video.camera_track()),
            ))
            .expect("attach");
        sender.set_track(None).expect("detach must accept nullptr");
        assert!(sender.track().is_none());
        peer.close();
    }

    #[test]
    fn frame_sizes_survive_packing() {
        assert_eq!(unpack_size(pack_size(1280, 720)), Some((1280, 720)));
        assert_eq!(unpack_size(0), None);
    }

    #[test]
    fn the_video_mode_follows_the_environment_value() {
        assert_eq!(VideoMode::parse(None), VideoMode::Platform);
        assert_eq!(VideoMode::parse(Some("Pattern")), VideoMode::Pattern);
        assert_eq!(VideoMode::parse(Some("off")), VideoMode::Off);
        assert_eq!(VideoMode::parse(Some("whatever")), VideoMode::Platform);
    }

    #[tokio::test]
    async fn screen_sharing_keeps_maintain_resolution_across_motion_toggles_rebinds_and_restarts() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let make_lines = || {
            let camera = peer
                .add_transceiver_for_media(
                    MediaType::Video,
                    RtpTransceiverInit {
                        direction: RtpTransceiverDirection::SendRecv,
                        stream_ids: vec!["camera".into()],
                        send_encodings: Vec::new(),
                    },
                )
                .expect("camera");
            let share = peer
                .add_transceiver_for_media(
                    MediaType::Video,
                    RtpTransceiverInit {
                        direction: RtpTransceiverDirection::SendRecv,
                        stream_ids: vec!["screen".into()],
                        send_encodings: Vec::new(),
                    },
                )
                .expect("share");
            (camera, share)
        };
        let assert_share_sender =
            |share: &RtpTransceiver, expected_track_id: &str, expected_fps: f64| {
                let sender = share.sender();
                assert_eq!(sender.track().expect("share track").id(), expected_track_id);
                let parameters = sender.parameters();
                assert_eq!(
                    parameters.degradation_preference(),
                    Some(DegradationPreference::MaintainResolution)
                );
                assert!(parameters.encodings[0].active);
                assert_eq!(parameters.encodings[0].max_framerate, Some(expected_fps));
            };

        let (camera, share) = make_lines();
        let (updates, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        let share_track_id = video.share_track().id();
        video
            .set_lines(VideoLines {
                camera: camera.clone(),
                share: Some(share.clone()),
            })
            .expect("initial lines");
        video
            .start_camera(&DeviceChoice::SystemDefault)
            .expect("start camera");
        assert_eq!(
            camera.sender().parameters().degradation_preference(),
            Some(DegradationPreference::MaintainFramerate)
        );
        video.stop_camera();

        let source = ShareSource {
            id: 0,
            kind: ShareKind::Screen,
            title: String::new(),
            camera: None,
        };
        video.start_share(&source).expect("start share");
        assert_share_sender(&share, &share_track_id, f64::from(SCREEN_SHARE_FPS));

        let (camera_detail, share_detail) = make_lines();
        video
            .set_lines(VideoLines {
                camera: camera_detail,
                share: Some(share_detail.clone()),
            })
            .expect("rebind lines with motion off");
        assert!(!share.sender().parameters().encodings[0].active);
        assert_share_sender(&share_detail, &share_track_id, f64::from(SCREEN_SHARE_FPS));

        video
            .apply_send_limit(
                SendSource::Screen,
                &[SendLimit {
                    max_fps: Some(30.0),
                    ..SendLimit::default()
                }],
            )
            .expect("mixer 30 fps limit");
        assert_share_sender(&share_detail, &share_track_id, f64::from(SCREEN_SHARE_FPS));

        video.set_motion(true);
        assert_share_sender(&share_detail, &share_track_id, f64::from(MOTION_SHARE_FPS));

        video
            .apply_send_limit(
                SendSource::Screen,
                &[SendLimit {
                    max_fps: Some(7.5),
                    ..SendLimit::default()
                }],
            )
            .expect("mixer 7.5 fps limit");
        assert_share_sender(&share_detail, &share_track_id, f64::from(MOTION_SHARE_FPS));

        video.set_motion(false);
        assert_share_sender(&share_detail, &share_track_id, 7.5);
        video.set_motion(true);

        video
            .apply_send_limit(
                SendSource::Screen,
                &[SendLimit {
                    max_fps: Some(1.87),
                    ..SendLimit::default()
                }],
            )
            .expect("lowest mixer limit");
        assert_share_sender(&share_detail, &share_track_id, 1.87);

        let (camera_motion, share_motion) = make_lines();
        video
            .set_lines(VideoLines {
                camera: camera_motion,
                share: Some(share_motion.clone()),
            })
            .expect("rebind lines under mixer cap");
        assert!(!share_detail.sender().parameters().encodings[0].active);
        assert_share_sender(&share_motion, &share_track_id, 1.87);

        video.set_motion(false);
        assert_share_sender(&share_motion, &share_track_id, 1.87);

        video.set_motion(true);
        assert_share_sender(&share_motion, &share_track_id, 1.87);

        // Our hold: nothing that touches the sender meanwhile may switch it on again.
        assert!(video.set_share_paused(true).expect("pause"));
        assert!(!video.set_share_paused(true).expect("pause again"));
        let paused = |share: &RtpTransceiver| !share.sender().parameters().encodings[0].active;
        assert!(paused(&share_motion));
        let (camera_held, share_held) = make_lines();
        video
            .set_lines(VideoLines {
                camera: camera_held,
                share: Some(share_held.clone()),
            })
            .expect("rebind lines during the hold");
        assert!(paused(&share_held));
        video.share_offer_rolled_back();
        video
            .apply_pending_share_parameters()
            .expect("late parameters");
        assert!(paused(&share_held));
        video.set_motion(false);
        assert_eq!(
            video
                .apply_send_limit(
                    SendSource::Screen,
                    &[SendLimit {
                        max_fps: Some(5.0),
                        ..SendLimit::default()
                    }],
                )
                .expect("limit during the hold"),
            None
        );
        assert!(paused(&share_held));
        assert!(video.set_share_paused(false).expect("continue"));
        assert_share_sender(&share_held, &share_track_id, 5.0);

        // The user picks another source while the hold begins.
        video.portal_armed = true;
        assert!(!video.set_share_paused(true).expect("pause a re-pick"));
        assert!(paused(&share_held));
        assert!(video.accept_portal(video.portal_generation));
        video.start_share(&source).expect("start during the hold");
        assert!(paused(&share_held));
        assert!(video.set_share_paused(false).expect("continue the re-pick"));
        assert_share_sender(&share_held, &share_track_id, 5.0);
        let share_motion = share_held;

        video.stop_share();
        assert!(!share_motion.sender().parameters().encodings[0].active);

        video.arm_portal_for_test();
        let (camera_portal, share_portal) = make_lines();
        video
            .set_lines(VideoLines {
                camera: camera_portal,
                share: Some(share_portal.clone()),
            })
            .expect("rebind lines while portal picker is open");
        assert_eq!(
            share_portal.sender().parameters().degradation_preference(),
            None
        );
        assert!(video.accept_portal(video.portal_generation));
        video.start_share(&source).expect("start portal share");
        assert_share_sender(&share_portal, &share_track_id, 5.0);

        video.stop_share();
        peer.close();
    }

    #[tokio::test]
    async fn dropping_local_video_stops_captures_and_clears_lines() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let camera = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["camera".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("camera");
        let share = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["screen".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("share");
        let (updates, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video
            .set_lines(VideoLines {
                camera: camera.clone(),
                share: Some(share.clone()),
            })
            .expect("lines");
        video
            .start_camera(&DeviceChoice::SystemDefault)
            .expect("start camera");
        video
            .start_share(&ShareSource {
                id: 0,
                kind: ShareKind::Screen,
                title: String::new(),
                camera: None,
            })
            .expect("start share");
        assert!(camera.sender().track().is_some());
        assert!(share.sender().track().is_some());
        assert!(camera.sender().parameters().encodings[0].active);
        assert!(share.sender().parameters().encodings[0].active);

        drop(video);

        assert!(camera.sender().track().is_none());
        assert!(share.sender().track().is_none());
        assert!(!camera.sender().parameters().encodings[0].active);
        assert!(!share.sender().parameters().encodings[0].active);
        peer.close();
    }

    #[tokio::test]
    async fn camera_bitrate_cap_raises_and_clears_without_mixer_limits() {
        let factory = crate::devices::shared_factory();
        let peer = factory
            .create_peer_connection(RtcConfiguration::default())
            .expect("peer");
        let camera = peer
            .add_transceiver_for_media(
                MediaType::Video,
                RtpTransceiverInit {
                    direction: RtpTransceiverDirection::SendRecv,
                    stream_ids: vec!["camera".into()],
                    send_encodings: Vec::new(),
                },
            )
            .expect("camera transceiver");
        let (updates, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video
            .set_lines(VideoLines {
                camera: camera.clone(),
                share: None,
            })
            .expect("set lines");
        video
            .start_camera(&DeviceChoice::SystemDefault)
            .expect("start camera");

        video
            .cap_camera_bitrate(Some(500_000))
            .expect("initial cap");
        assert_eq!(
            camera.sender().parameters().encodings[0].max_bitrate,
            Some(500_000)
        );

        video
            .cap_camera_bitrate(Some(700_000))
            .expect("raise cap during recovery");
        assert_eq!(
            camera.sender().parameters().encodings[0].max_bitrate,
            Some(700_000)
        );

        video.cap_camera_bitrate(None).expect("clear cap");
        assert_eq!(camera.sender().parameters().encodings[0].max_bitrate, None);

        // Clearing the cap while the camera is stopped takes effect when the camera restarts.
        video
            .cap_camera_bitrate(Some(450_000))
            .expect("cap before stop");
        assert_eq!(
            camera.sender().parameters().encodings[0].max_bitrate,
            Some(450_000)
        );
        video.stop_camera();
        video
            .cap_camera_bitrate(None)
            .expect("clear cap while camera off");
        video
            .start_camera(&DeviceChoice::SystemDefault)
            .expect("restart camera after clearing cap");
        assert_eq!(camera.sender().parameters().encodings[0].max_bitrate, None);

        // With an explicit mixer limit, clearing the governor cap restores the mixer limit.
        video
            .apply_send_limit(
                SendSource::Camera,
                &[SendLimit {
                    max_bitrate: Some(1_200_000),
                    ..SendLimit::default()
                }],
            )
            .expect("apply mixer limit");
        video
            .cap_camera_bitrate(Some(500_000))
            .expect("cap below mixer limit");
        assert_eq!(
            camera.sender().parameters().encodings[0].max_bitrate,
            Some(500_000)
        );
        video
            .cap_camera_bitrate(Some(800_000))
            .expect("raise cap below mixer limit");
        assert_eq!(
            camera.sender().parameters().encodings[0].max_bitrate,
            Some(800_000)
        );
        video
            .cap_camera_bitrate(None)
            .expect("clear cap restores mixer limit");
        assert_eq!(
            camera.sender().parameters().encodings[0].max_bitrate,
            Some(1_200_000)
        );

        video.stop_camera();
        peer.close();
    }

    #[tokio::test]
    async fn camera_capture_summary_reports_gpu_and_cpu_compose_backend_and_timing() {
        use std::time::Duration;

        let factory = PeerConnectionFactory::default();
        let (updates, _rx) = tokio::sync::mpsc::unbounded_channel();
        let video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video.camera_stats.set_format("1280x720 MJPG 30fps");

        // Without background effects, no compose backend is emitted.
        let plain = video
            .camera_capture_summary()
            .expect("camera summary present");
        assert!(
            !plain.contains("compose="),
            "unexpected compose backend when effects off: {plain}"
        );

        // Background enabled, GPU composed with step timing.
        video.set_background(true, None);
        video.blur.set_composed_on_gpu(true);
        video
            .blur
            .note_gpu_steps(Duration::from_millis(1), Duration::from_millis(4));
        video.blur.set_inference(Duration::from_millis(3));
        let gpu_line = video.camera_capture_summary().expect("gpu summary present");
        assert!(
            gpu_line.contains("compose=gpu"),
            "expected compose=gpu: {gpu_line}"
        );
        assert!(
            gpu_line.contains("gpu=4.0ms"),
            "expected gpu timing: {gpu_line}"
        );

        // Background enabled, CPU fallback with step timing.
        video.blur.set_composed_on_gpu(false);
        video.blur.note_steps(
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(6),
        );
        let cpu_line = video.camera_capture_summary().expect("cpu summary present");
        assert!(
            cpu_line.contains("compose=cpu"),
            "expected compose=cpu: {cpu_line}"
        );
        assert!(
            cpu_line.contains("matte=2.0ms") && cpu_line.contains("background=6.0ms"),
            "expected CPU step timings: {cpu_line}"
        );

        // Background enabled with no new frames in this second still reports compose backend.
        let idle_cpu = video
            .camera_capture_summary()
            .expect("idle summary present");
        assert!(
            idle_cpu.contains("compose=cpu"),
            "expected compose=cpu when background active: {idle_cpu}"
        );
    }

    #[tokio::test]
    async fn compositor_events_drain_from_local_video_into_timeline() {
        let factory = PeerConnectionFactory::default();
        let (updates, _rx) = tokio::sync::mpsc::unbounded_channel();
        let video = LocalVideo::new(
            &factory,
            VideoMode::Pattern,
            VideoHub::new(updates.clone()),
            updates,
        );
        video
            .blur
            .push_compositor_event("active on Intel Arc (opened)");
        video
            .blur
            .push_compositor_event("cooldown 15s (3 consecutive timeouts)");

        let timeline = crate::timeline::Timeline::new(false);
        crate::call::media_ticks::record_compositor_events(&video, &timeline);

        let entries = timeline.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].label, "camera compositor");
        assert_eq!(entries[0].detail, "active on Intel Arc (opened)");
        assert_eq!(entries[1].label, "camera compositor");
        assert_eq!(entries[1].detail, "cooldown 15s (3 consecutive timeouts)");

        // Subsequent drain records nothing new.
        crate::call::media_ticks::record_compositor_events(&video, &timeline);
        assert_eq!(timeline.entries().len(), 2);
    }
}
