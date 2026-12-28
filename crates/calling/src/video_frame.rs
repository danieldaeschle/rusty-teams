use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use libwebrtc::video_frame::{
    BoxVideoBuffer, BoxVideoFrame, I420Buffer, NV12Buffer, VideoBuffer, VideoFormatType,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::control::CallUpdate;

/// Environment killswitch: `CALLING_GPU_VIDEO=0` forces CPU YUV scaling and YUV->BGRA conversion
/// instead of publishing raw YUV planes for GPU conversion in the renderer.
pub const GPU_VIDEO_ENV: &str = "CALLING_GPU_VIDEO";

fn parse_gpu_video_env(value: Option<&str>) -> bool {
    value != Some("0")
}

/// Whether the window converts YUV on the graphics card. Until it says so, frames are converted
/// here: without a graphics card that is the cheaper way.
static WINDOW_TAKES_YUV: AtomicBool = AtomicBool::new(false);

pub fn set_window_takes_yuv(takes: bool) {
    WINDOW_TAKES_YUV.store(takes, Ordering::Relaxed);
}

pub fn gpu_video_enabled() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    WINDOW_TAKES_YUV.load(Ordering::Relaxed)
        && *ALLOWED.get_or_init(|| {
            let value = std::env::var(GPU_VIDEO_ENV).ok();
            parse_gpu_video_env(value.as_deref())
        })
}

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

/// Planar or semi-planar 4:2:0 pixel format carried directly to the GPU renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoPixelFormat {
    I420,
    Nv12,
}

/// Raw 4:2:0 YUV frame plus target display dimensions for GPU YUV->BGRA conversion and scaling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YuvPicture {
    pub format: VideoPixelFormat,
    pub src_width: u32,
    pub src_height: u32,
    pub width: u32,
    pub height: u32,
    pub y_stride: u32,
    pub uv_stride: u32,
    pub v_stride: u32,
    pub y: Vec<u8>,
    pub u_or_uv: Vec<u8>,
    pub v: Vec<u8>,
    pub flip_horizontal: bool,
}

impl YuvPicture {
    /// Returns true if dimensions, strides, and backing plane lengths are valid for conversion.
    pub fn is_valid(&self) -> bool {
        if self.src_width < 2
            || self.src_height < 2
            || self.width == 0
            || self.height == 0
            || i32::try_from(self.src_width).is_err()
            || i32::try_from(self.src_height).is_err()
            || i32::try_from(self.width).is_err()
            || i32::try_from(self.height).is_err()
        {
            return false;
        }
        let Some(y_needed) = (self.y_stride as usize)
            .checked_mul(self.src_height as usize - 1)
            .and_then(|rows| rows.checked_add(self.src_width as usize))
        else {
            return false;
        };
        if self.y_stride < self.src_width || self.y.len() < y_needed {
            return false;
        }
        let cw = self.src_width.div_ceil(2);
        let ch = self.src_height.div_ceil(2);
        match self.format {
            VideoPixelFormat::I420 => {
                let Some(u_needed) = (self.uv_stride as usize)
                    .checked_mul(ch as usize - 1)
                    .and_then(|rows| rows.checked_add(cw as usize))
                else {
                    return false;
                };
                let Some(v_needed) = (self.v_stride as usize)
                    .checked_mul(ch as usize - 1)
                    .and_then(|rows| rows.checked_add(cw as usize))
                else {
                    return false;
                };
                self.uv_stride >= cw
                    && self.v_stride >= cw
                    && self.u_or_uv.len() >= u_needed
                    && self.v.len() >= v_needed
            }
            VideoPixelFormat::Nv12 => {
                let Some(row_bytes) = (cw as usize).checked_mul(2) else {
                    return false;
                };
                let Some(uv_needed) = (self.uv_stride as usize)
                    .checked_mul(ch as usize - 1)
                    .and_then(|rows| rows.checked_add(row_bytes))
                else {
                    return false;
                };
                (self.uv_stride as usize) >= row_bytes && self.u_or_uv.len() >= uv_needed
            }
        }
    }

    /// Converts this YUV frame to BGRA on the CPU (used as fallback or by tests draining BGRA).
    pub fn to_bgra(&self) -> VideoPicture {
        if !self.is_valid() {
            return VideoPicture {
                width: 0,
                height: 0,
                bgra: Vec::new(),
            };
        }
        let mut picture = match self.format {
            VideoPixelFormat::I420 => {
                let mut i420 = I420Buffer::with_strides(
                    self.src_width,
                    self.src_height,
                    self.y_stride,
                    self.uv_stride,
                    self.v_stride,
                );
                let (dy, du, dv) = i420.data_mut();
                let y_len = dy.len().min(self.y.len());
                dy[..y_len].copy_from_slice(&self.y[..y_len]);
                let u_len = du.len().min(self.u_or_uv.len());
                du[..u_len].copy_from_slice(&self.u_or_uv[..u_len]);
                let v_len = dv.len().min(self.v.len());
                dv[..v_len].copy_from_slice(&self.v[..v_len]);
                if (self.width, self.height) != (self.src_width, self.src_height) {
                    let scaled = i420.scale(self.width as i32, self.height as i32);
                    bgra_from_buffer(&scaled)
                } else {
                    bgra_from_buffer(&i420)
                }
            }
            VideoPixelFormat::Nv12 => {
                let mut nv12 = NV12Buffer::with_strides(
                    self.src_width,
                    self.src_height,
                    self.y_stride,
                    self.uv_stride,
                );
                let (dy, duv) = nv12.data_mut();
                let y_len = dy.len().min(self.y.len());
                dy[..y_len].copy_from_slice(&self.y[..y_len]);
                let uv_len = duv.len().min(self.u_or_uv.len());
                duv[..uv_len].copy_from_slice(&self.u_or_uv[..uv_len]);
                if (self.width, self.height) != (self.src_width, self.src_height) {
                    let scaled = nv12.scale(self.width as i32, self.height as i32);
                    bgra_from_buffer(&scaled)
                } else {
                    bgra_from_buffer(&nv12)
                }
            }
        };
        if self.flip_horizontal {
            picture.flip_horizontally();
        }
        picture
    }
}

/// Frame carried through [`VideoHub`]: either CPU-converted BGRA or raw YUV for GPU conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoSurface {
    Bgra(VideoPicture),
    Yuv(YuvPicture),
}

impl VideoSurface {
    pub fn into_bgra(self) -> VideoPicture {
        match self {
            VideoSurface::Bgra(picture) => picture,
            VideoSurface::Yuv(yuv) => yuv.to_bgra(),
        }
    }

    pub fn to_bgra(&self) -> VideoPicture {
        match self {
            VideoSurface::Bgra(picture) => picture.clone(),
            VideoSurface::Yuv(yuv) => yuv.to_bgra(),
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
    frames: Mutex<HashMap<VideoKey, Arc<VideoSurface>>>,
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

    pub fn publish_surface(&self, key: VideoKey, surface: VideoSurface) {
        self.publish_surface_if(key, surface, || true);
    }

    /// Publishes only if `current` holds while the frames are locked, so a frame checked
    /// before a `forget` cannot land after it.
    pub fn publish_if(
        &self,
        key: VideoKey,
        picture: VideoPicture,
        current: impl FnOnce() -> bool,
    ) -> bool {
        self.publish_surface_if(key, VideoSurface::Bgra(picture), current)
    }

    pub fn publish_surface_if(
        &self,
        key: VideoKey,
        surface: VideoSurface,
        current: impl FnOnce() -> bool,
    ) -> bool {
        {
            let mut frames = self.frames.lock().expect("video frames lock");
            if !current() {
                return false;
            }
            frames.insert(key, Arc::new(surface));
        }
        if !self.pending.swap(true, Ordering::SeqCst) {
            let _ = self.notify.send(CallUpdate::VideoReady);
        }
        true
    }

    pub fn drain_surfaces(&self) -> Vec<(VideoKey, Arc<VideoSurface>)> {
        self.pending.store(false, Ordering::SeqCst);
        self.frames
            .lock()
            .expect("video frames lock")
            .drain()
            .collect()
    }

    pub fn drain(&self) -> Vec<(VideoKey, Arc<VideoPicture>)> {
        self.drain_surfaces()
            .into_iter()
            .map(|(key, surface)| {
                let picture = match Arc::try_unwrap(surface) {
                    Ok(VideoSurface::Bgra(picture)) => Arc::new(picture),
                    Ok(VideoSurface::Yuv(yuv)) => Arc::new(yuv.to_bgra()),
                    Err(shared) => Arc::new(shared.to_bgra()),
                };
                (key, picture)
            })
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

fn yuv_from_nv12(
    nv12: &NV12Buffer,
    target_width: u32,
    target_height: u32,
    flip_horizontal: bool,
) -> YuvPicture {
    let (y_stride, uv_stride) = nv12.strides();
    let (y, uv) = nv12.data();
    YuvPicture {
        format: VideoPixelFormat::Nv12,
        src_width: nv12.width(),
        src_height: nv12.height(),
        width: target_width,
        height: target_height,
        y_stride,
        uv_stride,
        v_stride: 0,
        y: y.to_vec(),
        u_or_uv: uv.to_vec(),
        v: Vec::new(),
        flip_horizontal,
    }
}

fn yuv_from_i420(
    i420: &I420Buffer,
    target_width: u32,
    target_height: u32,
    flip_horizontal: bool,
) -> YuvPicture {
    let (y_stride, u_stride, v_stride) = i420.strides();
    let (y, u, v) = i420.data();
    YuvPicture {
        format: VideoPixelFormat::I420,
        src_width: i420.width(),
        src_height: i420.height(),
        width: target_width,
        height: target_height,
        y_stride,
        uv_stride: u_stride,
        v_stride,
        y: y.to_vec(),
        u_or_uv: u.to_vec(),
        v: v.to_vec(),
        flip_horizontal,
    }
}

/// Captures an incoming decoded frame as a GPU-uploadable [`VideoSurface::Yuv`] on Linux when GPU
/// video is enabled (skipping CPU scaling and YUV->BGRA conversion), falling back to CPU BGRA when
/// disabled or on other platforms.
pub fn surface_from_frame(frame: BoxVideoFrame, max_width: u32) -> Option<VideoSurface> {
    if !gpu_video_enabled() {
        return picture_from_frame(frame, max_width).map(VideoSurface::Bgra);
    }
    let buffer: BoxVideoBuffer = frame.buffer;
    let (width, height) = (buffer.width(), buffer.height());
    let (target_width, target_height) = target_dimensions(width, height, max_width)?;
    if let Some(nv12) = buffer.as_nv12() {
        return Some(VideoSurface::Yuv(yuv_from_nv12(
            nv12,
            target_width,
            target_height,
            false,
        )));
    }
    if let Some(i420) = buffer.as_i420() {
        return Some(VideoSurface::Yuv(yuv_from_i420(
            i420,
            target_width,
            target_height,
            false,
        )));
    }
    let i420 = buffer.to_i420();
    Some(VideoSurface::Yuv(yuv_from_i420(
        &i420,
        target_width,
        target_height,
        false,
    )))
}

/// Captures an `I420Buffer` as a GPU-uploadable [`VideoSurface::Yuv`] on Linux when GPU video is
/// enabled, or converts/scales/mirrors on CPU otherwise.
pub fn surface_from_i420(
    i420: I420Buffer,
    max_width: u32,
    flip_horizontal: bool,
) -> Option<VideoSurface> {
    if !gpu_video_enabled() {
        let mut picture = picture_from_i420(i420, max_width)?;
        if flip_horizontal {
            picture.flip_horizontally();
        }
        return Some(VideoSurface::Bgra(picture));
    }
    let (width, height) = (i420.width(), i420.height());
    let (target_width, target_height) = target_dimensions(width, height, max_width)?;
    Some(VideoSurface::Yuv(yuv_from_i420(
        &i420,
        target_width,
        target_height,
        flip_horizontal,
    )))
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

    #[test]
    fn surface_from_frame_captures_raw_yuv_and_roundtrips_to_bgra() {
        use libwebrtc::video_frame::{VideoFrame, VideoRotation};

        set_window_takes_yuv(true);

        let nv12 = red_nv12(32, 24, 48, 48);
        let frame: BoxVideoFrame = VideoFrame::new(VideoRotation::VideoRotation0, Box::new(nv12));
        let surface = surface_from_frame(frame, 16).expect("nv12 surface");
        if gpu_video_enabled() {
            match &surface {
                VideoSurface::Yuv(yuv) => {
                    assert_eq!(yuv.format, VideoPixelFormat::Nv12);
                    assert_eq!((yuv.src_width, yuv.src_height), (32, 24));
                    assert_eq!((yuv.width, yuv.height), (16, 12));
                }
                VideoSurface::Bgra(_) => panic!("expected Yuv surface on Linux"),
            }
        }
        let bgra = surface.into_bgra();
        assert_eq!((bgra.width, bgra.height), (16, 12));
        assert_solid_red(&bgra);

        let i420 = red_i420(16, 12, 24, 16, 16);
        let surface = surface_from_i420(i420, 16, true).expect("i420 surface");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let hub = VideoHub::new(tx);
        hub.publish_surface(VideoKey::LocalCamera, surface);
        let drained = hub.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!((drained[0].1.width, drained[0].1.height), (16, 12));
        assert_solid_red(&drained[0].1);
    }

    #[test]
    fn parse_gpu_video_env_honors_zero_killswitch() {
        assert!(!parse_gpu_video_env(Some("0")));
        assert!(parse_gpu_video_env(Some("1")));
        assert!(parse_gpu_video_env(Some("")));
        assert!(parse_gpu_video_env(None));
    }

    #[test]
    fn surface_from_i420_flip_horizontal_mirrors_asymmetric_frame() {
        let mut i420 = I420Buffer::new(16, 8);
        let (y, u, v) = i420.data_mut();
        for row in 0..8 {
            for col in 0..16 {
                // Left half dark (Y=32), right half bright (Y=220)
                y[row * 16 + col] = if col < 8 { 32 } else { 220 };
            }
        }
        u.fill(128);
        v.fill(128);
        let unflipped = surface_from_i420(i420, 16, false).unwrap().into_bgra();

        let mut i420_b = I420Buffer::new(16, 8);
        let (y, u, v) = i420_b.data_mut();
        for row in 0..8 {
            for col in 0..16 {
                y[row * 16 + col] = if col < 8 { 32 } else { 220 };
            }
        }
        u.fill(128);
        v.fill(128);
        let flipped = surface_from_i420(i420_b, 16, true).unwrap().into_bgra();

        // Left pixel of unflipped must be dark; left pixel of flipped must be bright.
        assert!(unflipped.bgra[0] < 40);
        assert!(unflipped.bgra[15 * 4] > 200);
        assert!(flipped.bgra[0] > 200);
        assert!(flipped.bgra[15 * 4] < 40);
    }

    #[test]
    fn surface_from_frame_handles_fallback_format_and_edge_dimensions() {
        use libwebrtc::video_frame::{I444Buffer, VideoFrame, VideoRotation};

        // Non-4:2:0 format (I444) converts via buffer.to_i420() into I420 YUV when GPU video is enabled.
        let mut i444 = I444Buffer::new(16, 12);
        let (y, u, v) = i444.data_mut();
        y.fill(82);
        u.fill(90);
        v.fill(240);
        let frame: BoxVideoFrame = VideoFrame::new(VideoRotation::VideoRotation0, Box::new(i444));
        let surface = surface_from_frame(frame, 16).expect("i444 fallback surface");
        if gpu_video_enabled() {
            assert!(matches!(
                surface,
                VideoSurface::Yuv(YuvPicture {
                    format: VideoPixelFormat::I420,
                    ..
                })
            ));
        }
        assert_solid_red(&surface.into_bgra());

        // Odd dimensions round down to even target dimensions.
        let odd = red_i420(33, 25, 33, 17, 17);
        let odd_surface = surface_from_i420(odd, 64, false).expect("odd surface");
        let odd_bgra = odd_surface.into_bgra();
        assert_eq!((odd_bgra.width, odd_bgra.height), (32, 24));
        assert_solid_red(&odd_bgra);

        // Degenerate dimensions and max_width <= 1 return None.
        let tiny = I420Buffer::new(1, 8);
        assert!(surface_from_i420(tiny, 16, false).is_none());
        let ok = red_i420(8, 6, 8, 4, 4);
        assert!(surface_from_i420(ok, 1, false).is_none());

        // Invalid YuvPicture fails validation and returns empty picture safely without panicking.
        let bad = YuvPicture {
            format: VideoPixelFormat::Nv12,
            src_width: 16,
            src_height: 16,
            width: 16,
            height: 16,
            y_stride: 16,
            uv_stride: 16,
            v_stride: 0,
            y: vec![0; 4], // truncated
            u_or_uv: vec![128; 4],
            v: Vec::new(),
            flip_horizontal: false,
        };
        assert!(!bad.is_valid());
        assert!(bad.to_bgra().bgra.is_empty());
    }
}
