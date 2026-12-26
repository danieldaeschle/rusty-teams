use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use libwebrtc::video_frame::{
    BoxVideoBuffer, BoxVideoFrame, I420Buffer, VideoBuffer, VideoFormatType,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::control::CallUpdate;

pub const PERSON_FPS: u32 = 30;
pub const SCREEN_FPS: u32 = 15;
pub const PERSON_MAX_WIDTH: u32 = 640;
pub const SCREEN_MAX_WIDTH: u32 = 2560;
const BYTES_PER_PIXEL: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum VideoKey {
    Person(String),
    Screen,
    LocalCamera,
    LocalScreen,
}

impl VideoKey {
    pub fn max_width(&self) -> u32 {
        match self {
            VideoKey::Screen | VideoKey::LocalScreen => SCREEN_MAX_WIDTH,
            VideoKey::Person(_) | VideoKey::LocalCamera => PERSON_MAX_WIDTH,
        }
    }

    pub fn max_fps(&self) -> u32 {
        match self {
            VideoKey::Screen | VideoKey::LocalScreen => SCREEN_FPS,
            VideoKey::Person(_) | VideoKey::LocalCamera => PERSON_FPS,
        }
    }
}

/// BGRA, tightly packed, the byte order the GPU atlas of the UI expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPicture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl VideoPicture {
    pub fn flip_horizontally(&mut self) {
        for row in self
            .bgra
            .chunks_exact_mut(self.width as usize * BYTES_PER_PIXEL)
        {
            let (pixels, _) = row.as_chunks_mut::<BYTES_PER_PIXEL>();
            pixels.reverse();
        }
    }

    pub fn solid(width: u32, height: u32, blue: u8, green: u8, red: u8) -> Self {
        let pixel = [blue, green, red, u8::MAX];
        VideoPicture {
            width,
            height,
            bgra: pixel
                .iter()
                .copied()
                .cycle()
                .take(width as usize * height as usize * BYTES_PER_PIXEL)
                .collect(),
        }
    }
}

#[derive(Default)]
struct CameraIdentity {
    binding: Option<crate::camera::CameraBinding>,
    generation: u64,
    key: Option<String>,
    queued_picks: usize,
}

pub struct VideoHub {
    camera: Mutex<CameraIdentity>,
    frames: Mutex<HashMap<VideoKey, Arc<VideoPicture>>>,
    pending: AtomicBool,
    self_view_enabled: AtomicBool,
    notify: UnboundedSender<CallUpdate>,
}

impl VideoHub {
    pub fn new(notify: UnboundedSender<CallUpdate>) -> Arc<Self> {
        Arc::new(VideoHub {
            camera: Mutex::default(),
            frames: Mutex::default(),
            pending: AtomicBool::new(false),
            self_view_enabled: AtomicBool::new(true),
            notify,
        })
    }

    /// Controls whether the local camera capture thread converts, mirrors, and publishes
    /// self-view frames to this hub. WebRTC encoding continues regardless.
    pub fn set_self_view_enabled(&self, enabled: bool) {
        self.self_view_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn self_view_enabled(&self) -> bool {
        self.self_view_enabled.load(Ordering::Relaxed)
    }

    /// The device behind the self-view, independent of later default changes.
    pub fn camera_key(&self) -> Option<String> {
        self.camera.lock().expect("camera key lock").key.clone()
    }

    pub fn camera_identity(&self) -> (Option<String>, Option<crate::camera::CameraBinding>) {
        let camera = self.camera.lock().expect("camera key lock");
        (camera.key.clone(), camera.binding.clone())
    }

    /// Keep the separate preview suspended until the media loop processes
    /// every pick, including a pick that keeps the existing capture.
    pub fn queue_camera_pick(&self) {
        self.camera.lock().expect("camera key lock").queued_picks += 1;
    }

    pub fn finish_camera_pick(&self) {
        let mut camera = self.camera.lock().expect("camera key lock");
        camera.queued_picks = camera.queued_picks.saturating_sub(1);
    }

    pub fn camera_pick_pending(&self) -> bool {
        self.camera.lock().expect("camera key lock").queued_picks != 0
    }

    /// Invalidate outstanding checks even if a stopped capture is still in its callback.
    pub(crate) fn reset_camera_key(&self) {
        let mut camera = self.camera.lock().expect("camera key lock");
        camera.generation = camera.generation.wrapping_add(1);
        camera.key = None;
        camera.binding = None;
        drop(camera);
        self.forget(&VideoKey::LocalCamera);
        // CallPictures retains a second copy after draining the hub.
        let _ = self
            .notify
            .send(CallUpdate::VideoStopped(VideoKey::LocalCamera));
    }

    pub(crate) fn camera_generation(&self) -> u64 {
        self.camera.lock().expect("camera key lock").generation
    }

    /// Publish the identity and menu together, before any replacement can report.
    pub(crate) fn publish_camera_check(
        &self,
        generation: u64,
        key: Option<String>,
        report: impl FnOnce(),
    ) {
        let mut camera = self.camera.lock().expect("camera key lock");
        if camera.generation != generation {
            return;
        }
        // A menu pick that keeps the capture reports a list but no new open.
        if key.is_some() {
            camera.binding = key
                .clone()
                .and_then(crate::camera::CameraBinding::for_capture);
            camera.key = key;
        }
        report();
    }

    pub fn publish(&self, key: VideoKey, picture: VideoPicture) {
        self.publish_if(key, picture, || true);
    }

    /// Publishes only if `current` holds while the frames are locked, so a frame checked
    /// before a `forget` cannot land after it.
    pub fn publish_if(
        &self,
        key: VideoKey,
        picture: VideoPicture,
        current: impl FnOnce() -> bool,
    ) -> bool {
        {
            let mut frames = self.frames.lock().expect("video frames lock");
            if !current() {
                return false;
            }
            frames.insert(key, Arc::new(picture));
        }
        if !self.pending.swap(true, Ordering::SeqCst) {
            let _ = self.notify.send(CallUpdate::VideoReady);
        }
        true
    }

    pub fn drain(&self) -> Vec<(VideoKey, Arc<VideoPicture>)> {
        self.pending.store(false, Ordering::SeqCst);
        self.frames
            .lock()
            .expect("video frames lock")
            .drain()
            .collect()
    }

    pub fn forget(&self, key: &VideoKey) {
        self.frames.lock().expect("video frames lock").remove(key);
    }
}

/// Limits a video source to a frame rate and keeps its average there: a late frame does not
/// cost the next one its slot, and a pause leaves no slots for a burst.
pub struct FrameGate {
    period: Duration,
    due: Option<Instant>,
}

impl FrameGate {
    pub fn new(frames_per_second: u32) -> Self {
        FrameGate {
            period: Duration::from_secs(1) / frames_per_second.max(1),
            due: None,
        }
    }

    pub fn admit(&mut self, now: Instant) -> bool {
        let due = self.due.unwrap_or(now);
        if due.saturating_duration_since(now) > self.period / 3 {
            return false;
        }
        let paused = now.saturating_duration_since(due) >= self.period;
        self.due = Some(if paused { now } else { due } + self.period);
        true
    }
}

pub fn fit_width(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    if width <= max_width || width == 0 {
        return (width & !1, height & !1);
    }
    let scaled_height = (u64::from(height) * u64::from(max_width) / u64::from(width)) as u32;
    (max_width & !1, scaled_height.max(2) & !1)
}

fn target_dimensions(width: u32, height: u32, max_width: u32) -> Option<(u32, u32)> {
    if width < 2 || height < 2 {
        return None;
    }
    let (target_width, target_height) = fit_width(width, height, max_width);
    if target_width < 2 || target_height < 2 {
        return None;
    }
    let stride = target_width.checked_mul(BYTES_PER_PIXEL as u32)?;
    i32::try_from(stride).ok()?;
    i32::try_from(target_height).ok()?;
    (stride as usize).checked_mul(target_height as usize)?;
    Some((target_width, target_height))
}

pub fn picture_from_frame(frame: BoxVideoFrame, max_width: u32) -> Option<VideoPicture> {
    let buffer: BoxVideoBuffer = frame.buffer;
    let (width, height) = (buffer.width(), buffer.height());
    let (target_width, target_height) = target_dimensions(width, height, max_width)?;
    if let Some(nv12) = buffer.as_nv12() {
        return Some(if (target_width, target_height) != (width, height) {
            let scaled = nv12.scale(target_width as i32, target_height as i32);
            bgra_from_buffer(&scaled)
        } else {
            bgra_from_buffer(nv12)
        });
    }
    if let Some(i420) = buffer.as_i420() {
        return Some(if (target_width, target_height) != (width, height) {
            let scaled = i420.scale(target_width as i32, target_height as i32);
            bgra_from_buffer(&scaled)
        } else {
            bgra_from_buffer(i420)
        });
    }
    picture_from_i420(buffer.to_i420(), max_width)
}

pub fn picture_from_i420(i420: I420Buffer, max_width: u32) -> Option<VideoPicture> {
    let (width, height) = (i420.width(), i420.height());
    let (target_width, target_height) = target_dimensions(width, height, max_width)?;
    if (target_width, target_height) != (width, height) {
        let scaled = i420.scale(target_width as i32, target_height as i32);
        return Some(bgra_from_buffer(&scaled));
    }
    Some(bgra_from_buffer(&i420))
}

pub fn bgra_from_i420(i420: I420Buffer) -> VideoPicture {
    bgra_from_buffer(&i420)
}

fn bgra_from_buffer(buffer: &impl VideoBuffer) -> VideoPicture {
    let (width, height) = (buffer.width(), buffer.height());
    let stride = width
        .checked_mul(BYTES_PER_PIXEL as u32)
        .expect("video stride overflow");
    let width_i32 = i32::try_from(width).expect("video width exceeds i32::MAX");
    let height_i32 = i32::try_from(height).expect("video height exceeds i32::MAX");
    assert!(
        i32::try_from(stride).is_ok(),
        "video stride exceeds i32::MAX"
    );
    let len = (stride as usize)
        .checked_mul(height as usize)
        .expect("video buffer size overflow");
    let mut bgra = vec![0u8; len];
    buffer.to_argb(
        VideoFormatType::ARGB,
        &mut bgra,
        stride,
        width_i32,
        height_i32,
    );
    VideoPicture {
        width,
        height,
        bgra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libwebrtc::video_frame::NV12Buffer;

    #[test]
    fn camera_replacement_invalidates_queued_and_displayed_frames() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(tx);
        let frame = || VideoPicture {
            width: 1,
            height: 1,
            bgra: vec![0; 4],
        };
        hub.publish(VideoKey::LocalCamera, frame());
        hub.publish(VideoKey::LocalScreen, frame());
        assert!(matches!(rx.try_recv(), Ok(CallUpdate::VideoReady)));
        hub.reset_camera_key();
        assert!(matches!(
            rx.try_recv(),
            Ok(CallUpdate::VideoStopped(VideoKey::LocalCamera))
        ));
        let frames = hub.drain();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0, VideoKey::LocalScreen);
    }

    #[test]
    fn flipping_mirrors_every_row() {
        let mut picture = VideoPicture {
            width: 3,
            height: 2,
            bgra: (0u8..24).collect(),
        };
        picture.flip_horizontally();
        assert_eq!(&picture.bgra[..12], &[8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3]);
        assert_eq!(&picture.bgra[12..16], &[20, 21, 22, 23]);
    }

    #[test]
    fn the_gate_caps_a_fast_source_at_thirty_frames_a_second() {
        let mut gate = FrameGate::new(30);
        let start = Instant::now();
        let admitted = (0..120)
            .filter(|tick| gate.admit(start + Duration::from_millis(tick * 8)))
            .count();
        assert!(
            (28..=32).contains(&admitted),
            "{admitted} frames in a second"
        );
    }

    #[test]
    fn the_gate_keeps_every_frame_of_a_steady_thirty_fps_source() {
        let mut gate = FrameGate::new(30);
        let start = Instant::now();
        let admitted = (0..30)
            .filter(|tick| gate.admit(start + Duration::from_micros(tick * 33_000)))
            .count();
        assert_eq!(admitted, 30);
    }

    #[test]
    fn a_late_frame_does_not_cost_the_next_one() {
        let mut gate = FrameGate::new(30);
        let start = Instant::now();
        let period = Duration::from_secs(1) / 30;
        for tick in 0..60 {
            let late = if tick % 2 == 1 {
                period / 4
            } else {
                Duration::ZERO
            };
            assert!(gate.admit(start + period * tick + late), "frame {tick}");
        }
    }

    #[test]
    fn a_pause_leaves_no_burst_behind() {
        let mut gate = FrameGate::new(30);
        let start = Instant::now();
        assert!(gate.admit(start));
        let resumed = start + Duration::from_secs(5);
        assert!(gate.admit(resumed));
        assert!(!gate.admit(resumed + Duration::from_millis(5)));
        assert!(gate.admit(resumed + Duration::from_millis(33)));
    }

    #[test]
    fn wide_frames_shrink_to_the_cap_with_even_sides() {
        assert_eq!(fit_width(1920, 1080, 640), (640, 360));
        assert_eq!(fit_width(1280, 720, 640), (640, 360));
        assert_eq!(fit_width(321, 241, 640), (320, 240));
        assert_eq!(fit_width(1000, 1001, 500), (500, 500));
    }

    #[test]
    fn the_hub_notifies_once_until_it_is_drained() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(sender);
        hub.publish(VideoKey::Screen, VideoPicture::solid(2, 2, 0, 0, 0));
        hub.publish(VideoKey::LocalCamera, VideoPicture::solid(2, 2, 0, 0, 0));
        hub.publish(VideoKey::Screen, VideoPicture::solid(4, 4, 0, 0, 0));
        assert!(matches!(receiver.try_recv(), Ok(CallUpdate::VideoReady)));
        assert!(receiver.try_recv().is_err());
        let drained = hub.drain();
        assert_eq!(drained.len(), 2);
        assert!(
            drained
                .iter()
                .any(|(key, picture)| *key == VideoKey::Screen && picture.width == 4)
        );
        hub.publish(VideoKey::Screen, VideoPicture::solid(2, 2, 0, 0, 0));
        assert!(matches!(receiver.try_recv(), Ok(CallUpdate::VideoReady)));
    }

    #[test]
    fn a_red_i420_frame_becomes_bgra_red() {
        let mut buffer = I420Buffer::new(4, 4);
        let (y_plane, u_plane, v_plane) = buffer.data_mut();
        y_plane.fill(82);
        u_plane.fill(90);
        v_plane.fill(240);
        let picture = bgra_from_i420(buffer);
        let [blue, green, red, alpha] = [
            picture.bgra[0],
            picture.bgra[1],
            picture.bgra[2],
            picture.bgra[3],
        ];
        assert!(
            red > 200 && green < 60 && blue < 60 && alpha == 255,
            "{blue} {green} {red} {alpha}"
        );
    }

    fn red_nv12(width: u32, height: u32, stride_y: u32, stride_uv: u32) -> NV12Buffer {
        let mut buffer = NV12Buffer::with_strides(width, height, stride_y, stride_uv);
        let (y_plane, uv_plane) = buffer.data_mut();
        // Fill padding with distinct sentinel values to catch stride bugs.
        y_plane.fill(235);
        uv_plane.fill(16);
        for row in 0..height as usize {
            let start = row * stride_y as usize;
            y_plane[start..start + width as usize].fill(82);
        }
        let chroma_width = width.div_ceil(2) as usize;
        let chroma_height = height.div_ceil(2) as usize;
        for row in 0..chroma_height {
            let start = row * stride_uv as usize;
            for col in 0..chroma_width {
                uv_plane[start + col * 2] = 90;
                uv_plane[start + col * 2 + 1] = 240;
            }
        }
        buffer
    }

    #[test]
    fn a_red_nv12_frame_matches_i420_bgra_output() {
        use libwebrtc::video_frame::native::VideoFrameBufferExt;
        use libwebrtc::video_frame::{VideoFrame, VideoRotation};

        let nv12 = red_nv12(8, 6, 8, 8);
        let reference = picture_from_i420(nv12.to_i420(), 640).expect("reference picture");
        let frame: BoxVideoFrame = VideoFrame::new(VideoRotation::VideoRotation0, Box::new(nv12));
        let direct = picture_from_frame(frame, 640).expect("direct nv12 picture");
        assert_eq!(direct.width, reference.width);
        assert_eq!(direct.height, reference.height);
        assert_eq!(direct.bgra, reference.bgra);
    }

    fn assert_solid_red(picture: &VideoPicture) {
        let (pixels, remainder) = picture.bgra.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert_eq!(pixels.len(), (picture.width * picture.height) as usize);
        for &[blue, green, red, alpha] in pixels {
            assert!(
                red > 200 && green < 60 && blue < 60 && alpha == 255,
                "{blue} {green} {red} {alpha}"
            );
        }
    }

    fn red_i420(
        width: u32,
        height: u32,
        stride_y: u32,
        stride_u: u32,
        stride_v: u32,
    ) -> I420Buffer {
        let mut buffer = I420Buffer::with_strides(width, height, stride_y, stride_u, stride_v);
        let (y_plane, u_plane, v_plane) = buffer.data_mut();
        y_plane.fill(235);
        u_plane.fill(16);
        v_plane.fill(16);
        for row in 0..height as usize {
            let start = row * stride_y as usize;
            y_plane[start..start + width as usize].fill(82);
        }
        let chroma_width = width.div_ceil(2) as usize;
        let chroma_height = height.div_ceil(2) as usize;
        for row in 0..chroma_height {
            let start_u = row * stride_u as usize;
            let start_v = row * stride_v as usize;
            u_plane[start_u..start_u + chroma_width].fill(90);
            v_plane[start_v..start_v + chroma_width].fill(240);
        }
        buffer
    }

    #[test]
    fn padded_nv12_and_i420_frames_convert_unscaled_and_scaled_without_reading_padding() {
        use libwebrtc::video_frame::{VideoFrame, VideoRotation};

        // Unscaled padded NV12
        let nv12_unscaled = red_nv12(16, 12, 32, 32);
        let frame: BoxVideoFrame =
            VideoFrame::new(VideoRotation::VideoRotation0, Box::new(nv12_unscaled));
        let picture = picture_from_frame(frame, 640).expect("unscaled padded nv12");
        assert_eq!((picture.width, picture.height), (16, 12));
        assert_solid_red(&picture);

        // Downscaled padded NV12
        let nv12_scaled = red_nv12(16, 12, 32, 32);
        let frame: BoxVideoFrame =
            VideoFrame::new(VideoRotation::VideoRotation0, Box::new(nv12_scaled));
        let picture = picture_from_frame(frame, 8).expect("scaled padded nv12");
        assert_eq!((picture.width, picture.height), (8, 6));
        assert_solid_red(&picture);

        // Unscaled padded I420
        let i420_unscaled = red_i420(16, 12, 32, 16, 16);
        let frame: BoxVideoFrame =
            VideoFrame::new(VideoRotation::VideoRotation0, Box::new(i420_unscaled));
        let picture = picture_from_frame(frame, 640).expect("unscaled padded i420");
        assert_eq!((picture.width, picture.height), (16, 12));
        assert_solid_red(&picture);

        // Downscaled padded I420
        let i420_scaled = red_i420(16, 12, 32, 16, 16);
        let frame: BoxVideoFrame =
            VideoFrame::new(VideoRotation::VideoRotation0, Box::new(i420_scaled));
        let picture = picture_from_frame(frame, 8).expect("scaled padded i420");
        assert_eq!((picture.width, picture.height), (8, 6));
        assert_solid_red(&picture);
    }

    #[test]
    fn nv12_to_argb_matches_i420_for_all_pixel_formats() {
        use libwebrtc::video_frame::native::VideoFrameBufferExt;

        let nv12 = red_nv12(8, 6, 16, 16);
        let i420 = nv12.to_i420();
        let stride = 8 * BYTES_PER_PIXEL as u32;
        for format in [
            VideoFormatType::ARGB,
            VideoFormatType::ABGR,
            VideoFormatType::BGRA,
            VideoFormatType::RGBA,
        ] {
            let mut from_nv12 = vec![0u8; stride as usize * 6];
            let mut from_i420 = vec![0u8; stride as usize * 6];
            nv12.to_argb(format, &mut from_nv12, stride, 8, 6);
            i420.to_argb(format, &mut from_i420, stride, 8, 6);
            assert_eq!(from_nv12, from_i420, "mismatch for {format:?}");
        }
    }

    #[test]
    fn odd_sized_nv12_and_i420_frames_shrink_to_even_dimensions() {
        use libwebrtc::video_frame::{VideoFrame, VideoRotation};

        let nv12 = red_nv12(33, 25, 48, 48);
        let nv12_frame: BoxVideoFrame =
            VideoFrame::new(VideoRotation::VideoRotation0, Box::new(nv12));
        let nv12_pic = picture_from_frame(nv12_frame, 640).expect("odd nv12 picture");
        assert_eq!((nv12_pic.width, nv12_pic.height), (32, 24));
        assert_solid_red(&nv12_pic);

        let i420 = red_i420(33, 25, 48, 24, 24);
        let i420_frame: BoxVideoFrame =
            VideoFrame::new(VideoRotation::VideoRotation0, Box::new(i420));
        let i420_pic = picture_from_frame(i420_frame, 640).expect("odd i420 picture");
        assert_eq!((i420_pic.width, i420_pic.height), (32, 24));
        assert_solid_red(&i420_pic);
    }

    #[test]
    fn non_i420_non_nv12_frames_convert_through_fallback_path() {
        use libwebrtc::video_frame::{I444Buffer, VideoFrame, VideoRotation};

        let mut i444 = I444Buffer::new(8, 6);
        let (y, u, v) = i444.data_mut();
        y.fill(82);
        u.fill(90);
        v.fill(240);
        let frame: BoxVideoFrame = VideoFrame::new(VideoRotation::VideoRotation0, Box::new(i444));
        let picture = picture_from_frame(frame, 640).expect("fallback i444 picture");
        assert_eq!((picture.width, picture.height), (8, 6));
        assert_solid_red(&picture);
    }

    #[test]
    fn picture_from_frame_returns_none_for_zero_or_one_max_width() {
        use libwebrtc::video_frame::{VideoFrame, VideoRotation};

        let nv12 = red_nv12(8, 6, 8, 8);
        let frame: BoxVideoFrame = VideoFrame::new(VideoRotation::VideoRotation0, Box::new(nv12));
        assert!(picture_from_frame(frame, 1).is_none());

        let i420 = I420Buffer::new(8, 6);
        let frame: BoxVideoFrame = VideoFrame::new(VideoRotation::VideoRotation0, Box::new(i420));
        assert!(picture_from_frame(frame, 0).is_none());
    }
}
