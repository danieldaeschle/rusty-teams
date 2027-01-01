use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::blur::{BackgroundMode, BlurSettings, BlurStage, MaskSource};
use crate::framing::{CropPlanner, Subject, crop_and_scale, find_subject, is_full_frame};
use crate::gpu_compositor::GpuCompositorController;
use crate::green_screen::{ScreenColor, ScreenKey};
use crate::latest::Latest;
use crate::luma_effects::{
    apply_table, gamma_table, mean_luma, smooth_gamma, soften_luma, target_gamma,
};
use crate::mask::Mask;
use crate::matte::{Matte, Planes, refine, tighten_edges};
use crate::motion::{GRID_WIDTH, LumaGrid, propagate};
use crate::presenter_mode::{Cutout, PresenterMode};
use crate::send_control::fit_max_fs;

pub const SOFT_FOCUS_DEFAULT: u8 = 50;
const AVERAGE_WEIGHT: f64 = 0.1;
const FIRST_FRAME_GAP: Duration = Duration::from_millis(33);
const GAMMA_NEUTRAL: f32 = 1.;
const GAMMA_VISIBLE: f32 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraEffects {
    pub mirror: bool,
    pub auto_framing: bool,
    pub adjust_brightness: bool,
    pub soft_focus: bool,
    pub soft_focus_strength: u8,
    pub green_screen: bool,
    /// Kept while `green_screen` is off.
    pub screen_color: Option<ScreenColor>,
}

impl Default for CameraEffects {
    fn default() -> Self {
        CameraEffects {
            mirror: true,
            auto_framing: false,
            adjust_brightness: false,
            soft_focus: false,
            soft_focus_strength: SOFT_FOCUS_DEFAULT,
            green_screen: false,
            screen_color: None,
        }
    }
}

impl CameraEffects {
    pub fn needs_mask(&self) -> bool {
        self.auto_framing || self.soft_focus
    }

    pub fn alters_frame(&self) -> bool {
        self.auto_framing || self.adjust_brightness || self.soft_focus
    }

    pub fn to_meta(&self) -> String {
        format!(
            "mirror={},framing={},brightness={},soft_focus={},strength={},green_screen={},screen={}",
            u8::from(self.mirror),
            u8::from(self.auto_framing),
            u8::from(self.adjust_brightness),
            u8::from(self.soft_focus),
            self.soft_focus_strength,
            u8::from(self.green_screen),
            self.screen_color
                .map(ScreenColor::to_hex)
                .unwrap_or_default()
        )
    }

    pub fn from_meta(value: &str) -> Self {
        let mut effects = CameraEffects::default();
        for (key, setting) in value.split(',').filter_map(|part| part.split_once('=')) {
            match key {
                "mirror" => effects.mirror = setting == "1",
                "framing" => effects.auto_framing = setting == "1",
                "brightness" => effects.adjust_brightness = setting == "1",
                "soft_focus" => effects.soft_focus = setting == "1",
                "green_screen" => effects.green_screen = setting == "1",
                "screen" => effects.screen_color = ScreenColor::from_hex(setting),
                "strength" => {
                    effects.soft_focus_strength = setting
                        .parse()
                        .map_or(SOFT_FOCUS_DEFAULT, |strength: u8| strength.min(100))
                }
                _ => {}
            }
        }
        effects
    }
}

/// What the camera itself says about the person in a frame.
#[derive(Default)]
pub enum CameraMask {
    /// This camera has no mask, our own model makes one.
    #[default]
    None,
    /// The camera was asked for masks and this frame came without one.
    Missing,
    /// The mask of exactly this frame.
    Ready(Mask),
}

/// Frames without a mask before our own model takes over from the camera.
const MISSING_LIMIT: u32 = 15;
/// Frames the last mask of the camera still fits.
const STALE_LIMIT: u32 = 3;

/// Runs on the effects thread: brightness, soft focus, background and auto framing share one mask per frame.
pub struct EffectsStage {
    settings: Arc<BlurSettings>,
    blur: BlurStage,
    masks: Option<MaskSource>,
    /// Frames in a row the camera left without its mask.
    missing: u32,
    camera_masks: bool,
    screen_key: ScreenKey,
    /// The mask of this frame comes from the green screen.
    keyed: bool,
    shown: Mask,
    outgoing_shown: Option<(Mask, f32)>,
    unavailable: bool,
    subject: Option<Subject>,
    planner: CropPlanner,
    gamma: f32,
    previous_frame: Option<Instant>,
    processed: u64,
    average_ms: f64,
    last_background_activation: u64,
    gpu: GpuCompositorController,
}

fn blend_mattes(outgoing: &Matte, incoming: &Matte, weight: f32) -> Matte {
    let clamped = weight.clamp(0., 1.);
    let alpha = outgoing
        .alpha
        .iter()
        .zip(&incoming.alpha)
        .map(|(&old, &new)| {
            (f32::from(old) * (1. - clamped) + f32::from(new) * clamped + 0.5) as u8
        })
        .collect();
    Matte {
        width: incoming.width,
        height: incoming.height,
        alpha,
    }
}

impl EffectsStage {
    pub fn new(settings: Arc<BlurSettings>) -> Self {
        Self::with_gpu_controller(settings, GpuCompositorController::default_for_platform())
    }

    #[cfg(test)]
    pub(crate) fn with_gpu_compositor(
        settings: Arc<BlurSettings>,
        factory: Arc<dyn crate::gpu_compositor::GpuCompositorFactory>,
        clock: Arc<dyn crate::gpu_compositor::CompositorClock>,
    ) -> Self {
        Self::with_gpu_controller(
            settings,
            GpuCompositorController::with_factory(factory, clock),
        )
    }

    fn with_gpu_controller(settings: Arc<BlurSettings>, gpu: GpuCompositorController) -> Self {
        let last_background_activation = settings.background_activation();
        EffectsStage {
            blur: BlurStage::new(settings.clone()),
            settings,
            masks: None,
            missing: 0,
            camera_masks: false,
            screen_key: ScreenKey::default(),
            keyed: false,
            shown: Mask::default(),
            outgoing_shown: None,
            unavailable: false,
            subject: None,
            planner: CropPlanner::default(),
            gamma: GAMMA_NEUTRAL,
            previous_frame: None,
            processed: 0,
            average_ms: 0.,
            last_background_activation,
            gpu,
        }
    }

    pub fn apply_i420(&mut self, buffer: I420Buffer) -> I420Buffer {
        self.apply(buffer, CameraMask::None)
    }

    pub fn apply(&mut self, buffer: I420Buffer, camera_mask: CameraMask) -> I420Buffer {
        let mut buffer = self.apply_effects(buffer, camera_mask);
        // The room shows in this mode, so the picture is the one with blur and background.
        if self.settings.presenter_mode() == PresenterMode::SideBySide {
            self.settings
                .set_cutout(Cutout::whole(&mut buffer).map(Arc::new));
        }
        buffer
    }

    fn apply_effects(&mut self, mut buffer: I420Buffer, camera_mask: CameraMask) -> I420Buffer {
        let effects = self.settings.effects();
        let background = self.settings.background();
        let background_activation = self.settings.background_activation();
        if background == BackgroundMode::Enabled
            && background_activation != self.last_background_activation
        {
            self.gpu.cancel_cooldown();
            // Only here: a background turned on after `background()` was read counts at the next frame.
            self.last_background_activation = background_activation;
        }
        let blur = background != BackgroundMode::Off;
        let presenter_mode = self.settings.presenter_mode();
        let cuts_out = presenter_mode.cuts_out();
        let pending = background == BackgroundMode::Pending;
        // Only the screen-share cutout can use camera pixels under the cover.
        let needs_mask = cuts_out || (!pending && (blur || effects.needs_mask()));
        if !needs_mask {
            if let Some(masks) = &mut self.masks {
                masks.pause();
            }
            self.missing = 0;
            self.keyed = false;
            self.shown = Mask::default();
            self.outgoing_shown = None;
            self.subject = None;
        }
        if background != BackgroundMode::Enabled {
            self.settings.set_composed_on_gpu(false);
        }
        if pending && !cuts_out {
            self.previous_frame = None;
            self.blur.background_only(&mut buffer);
            return buffer;
        }
        if !blur && !cuts_out && !effects.alters_frame() {
            self.previous_frame = None;
            return buffer;
        }
        let started = Instant::now();
        // The shared content shows the picture larger than the camera's own tile.
        if background == BackgroundMode::Enabled && presenter_mode == PresenterMode::ContentOnly {
            buffer = fit_send_size(buffer, self.settings.send_max_fs());
        }
        let elapsed = self
            .previous_frame
            .replace(started)
            .map_or(FIRST_FRAME_GAP, |previous| started.duration_since(previous));
        let (width, height) = (buffer.width() as usize, buffer.height() as usize);
        if effects.adjust_brightness {
            self.adjust_brightness(&mut buffer, width, height, elapsed);
        }
        let mut mask_time = Duration::ZERO;
        let mask_started = Instant::now();
        let track_subject = effects.auto_framing && !pending;
        let fresh = needs_mask
            .then(|| {
                self.keyed = self.key_screen(&buffer, track_subject);
                match self.keyed {
                    true => Some(true),
                    false => self.person_mask(&buffer, camera_mask, track_subject),
                }
            })
            .flatten();
        if let Some(fresh) = fresh {
            mask_time = mask_started.elapsed();
            if effects.soft_focus {
                self.soften(&mut buffer, width, height, effects.soft_focus_strength);
            }
            if cuts_out && fresh {
                self.publish_cutout(&mut buffer, presenter_mode);
            }
        }
        if blur {
            if pending || fresh.is_none() || self.shown.is_empty() {
                // Segment the original frame above, but never deliver it while unprotected.
                self.settings.set_composed_on_gpu(false);
                self.blur.background_only(&mut buffer);
                return buffer;
            }
            buffer = self.compose_background(buffer, mask_time);
        }
        buffer = self.frame(buffer, effects.auto_framing, elapsed);
        if let Some(masks) = &mut self.masks {
            masks.note_rest(started.elapsed().saturating_sub(mask_time));
        }
        self.record(started);
        buffer
    }

    fn adjust_brightness(
        &mut self,
        buffer: &mut I420Buffer,
        width: usize,
        height: usize,
        elapsed: Duration,
    ) {
        let stride = buffer.strides().0 as usize;
        let plane = buffer.data_mut().0;
        let target = target_gamma(mean_luma(plane, stride, width, height));
        self.gamma = smooth_gamma(self.gamma, target, elapsed);
        if (self.gamma - GAMMA_NEUTRAL).abs() > GAMMA_VISIBLE {
            apply_table(plane, stride, width, height, &gamma_table(self.gamma));
        }
    }

    /// Brings `shown` up to date and answers whether it is new; `None` without any mask to use.
    /// Whether a green screen gave the mask of this frame.
    fn key_screen(&mut self, buffer: &I420Buffer, track_subject: bool) -> bool {
        let mask =
            (self.settings.screen_color()).and_then(|color| self.screen_key.mask(buffer, color));
        let Some(mask) = mask else {
            if self.keyed {
                self.screen_key.forget();
                self.shown = Mask::default();
            }
            return false;
        };
        if let Some(masks) = &mut self.masks {
            masks.pause();
        }
        self.shown = mask;
        self.outgoing_shown = None;
        if track_subject {
            self.subject = find_subject(&self.shown.values, self.shown.width, self.shown.height);
        }
        true
    }

    fn person_mask(
        &mut self,
        buffer: &I420Buffer,
        camera_mask: CameraMask,
        track_subject: bool,
    ) -> Option<bool> {
        match camera_mask {
            CameraMask::Ready(mask) => {
                self.missing = 0;
                self.camera_masks = true;
                if let Some(masks) = &mut self.masks {
                    masks.pause();
                }
                self.shown = mask;
                self.outgoing_shown = None;
                if track_subject {
                    self.subject =
                        find_subject(&self.shown.values, self.shown.width, self.shown.height);
                }
                return Some(true);
            }
            CameraMask::Missing if self.missing < MISSING_LIMIT => {
                self.missing += 1;
                if self.missing > STALE_LIMIT {
                    self.shown = Mask::default();
                }
                return Some(false);
            }
            CameraMask::Missing | CameraMask::None => self.camera_masks = false,
        }
        self.load_masks()
            .then(|| self.refresh_mask(buffer, track_subject))
    }

    fn load_masks(&mut self) -> bool {
        if self.masks.is_none() && !self.unavailable {
            match MaskSource::new() {
                Ok(masks) => self.masks = Some(masks),
                Err(_) => {
                    self.unavailable = true;
                    self.settings.mark_unavailable();
                }
            }
        }
        if !self.unavailable && self.masks.as_ref().is_some_and(MaskSource::failed) {
            self.unavailable = true;
            self.masks = None;
            self.settings.mark_unavailable();
        }
        !self.unavailable
    }

    fn refresh_mask(&mut self, buffer: &I420Buffer, track_subject: bool) -> bool {
        let Some(masks) = self.masks.as_mut() else {
            return false;
        };
        let fresh = masks.refresh(|| frame_for_mask(buffer));
        if masks.mask().is_empty() {
            self.shown = Mask::default();
            self.outgoing_shown = None;
            self.subject = None;
            return fresh;
        }
        if masks.is_current() {
            self.shown.clone_from(masks.mask());
            self.outgoing_shown = masks
                .outgoing()
                .map(|(outgoing, weight)| (outgoing.clone(), weight));
        } else {
            let grid = LumaGrid::of(buffer);
            self.shown = propagate(masks.mask(), masks.reference(), &grid);
            self.outgoing_shown = masks
                .outgoing()
                .map(|(outgoing, weight)| (propagate(outgoing, masks.reference(), &grid), weight));
        }
        if track_subject && fresh {
            self.subject = find_subject(&self.shown.values, self.shown.width, self.shown.height);
        }
        fresh
    }

    fn publish_cutout(&self, buffer: &mut I420Buffer, mode: PresenterMode) {
        self.settings
            .set_cutout(Cutout::from_camera(buffer, &self.shown, mode).map(Arc::new));
    }

    fn soften(&self, buffer: &mut I420Buffer, width: usize, height: usize, strength: u8) {
        if self.shown.is_empty() {
            return;
        }
        let stride = buffer.strides().0 as usize;
        soften_luma(
            buffer.data_mut().0,
            stride,
            width,
            height,
            &self.shown,
            strength,
        );
    }

    fn compose_background(&mut self, mut buffer: I420Buffer, mask_time: Duration) -> I420Buffer {
        if let Some((mut outgoing, weight)) = self.outgoing_shown.take() {
            let started = Instant::now();
            tighten_edges(&mut outgoing);
            tighten_edges(&mut self.shown);
            let planes = Planes::of(&buffer);
            let outgoing_matte = refine(&outgoing, planes);
            let incoming_matte = refine(&self.shown, planes);
            let matte = blend_mattes(&outgoing_matte, &incoming_matte, weight);
            let matte_time = started.elapsed();
            self.blur.compose(&mut buffer, &matte);
            let background_time = started.elapsed() - matte_time;
            self.settings
                .note_steps(mask_time, matte_time, background_time);
            self.settings.set_composed_on_gpu(false);
            return buffer;
        }
        // Only shrink this frame's display copy, never the mask used for motion
        // tracking or smoothing across frames.
        tighten_edges(&mut self.shown);
        let gpu_started = Instant::now();
        if self.compose_on_gpu(&mut buffer) {
            self.settings
                .note_gpu_steps(mask_time, gpu_started.elapsed());
            return buffer;
        }
        let started = Instant::now();
        let matte = refine(&self.shown, Planes::of(&buffer));
        let matte_time = started.elapsed();
        self.blur.compose(&mut buffer, &matte);
        let background_time = started.elapsed() - matte_time;
        self.settings
            .note_steps(mask_time, matte_time, background_time);
        buffer
    }

    /// `false` leaves `buffer` untouched for the CPU path.
    fn compose_on_gpu(&mut self, buffer: &mut I420Buffer) -> bool {
        let (width, height) = (buffer.width() as usize, buffer.height() as usize);
        let backdrop = self.blur.backdrop(width, height);
        let composed = self.gpu.compose(buffer, &self.shown, backdrop);
        for event in self.gpu.drain_events() {
            let line = event.stderr_line();
            if event.is_warning() {
                log::warn!("{line}");
            } else {
                log::info!("{line}");
            }
            eprintln!("{line}");
            self.settings.push_compositor_event(event.timeline_detail());
        }
        self.settings.set_composed_on_gpu(composed);
        composed
    }

    fn frame(&mut self, buffer: I420Buffer, auto_framing: bool, elapsed: Duration) -> I420Buffer {
        if !auto_framing {
            self.planner.reset();
            self.subject = None;
            return buffer;
        }
        let crop = self.planner.advance(self.subject.as_ref(), elapsed);
        if is_full_frame(&crop) {
            buffer
        } else {
            crop_and_scale(&buffer, &crop)
        }
    }

    fn record(&mut self, started: Instant) {
        let elapsed = started.elapsed().as_secs_f64() * 1000.;
        self.average_ms = if self.processed == 0 {
            elapsed
        } else {
            self.average_ms * (1. - AVERAGE_WEIGHT) + elapsed * AVERAGE_WEIGHT
        };
        self.processed += 1;
        self.settings.set_average_ms(self.average_ms);
        if self.keyed {
            self.settings.set_model("green screen");
            self.settings.set_inference(Duration::ZERO);
        } else if self.camera_masks {
            self.settings.set_model("windows studio effects");
            self.settings.set_inference(Duration::ZERO);
        } else if let Some(masks) = &self.masks {
            self.settings.set_model(masks.model());
            self.settings.set_inference(masks.inference());
        }
    }
}

/// Blurring pixels the mixer scales away anyway costs most of the frame time on the CPU.
fn fit_send_size(buffer: I420Buffer, max_fs: u32) -> I420Buffer {
    match fit_max_fs(buffer.width(), buffer.height(), max_fs) {
        Some((width, height)) => buffer.scale(width as i32, height as i32),
        None => buffer,
    }
}

/// Runs the effects on a thread of its own, so capture never waits on them. Producers using
/// `submit` replace any unread frame; camera capture calls `skip_if_pending` before decoding so
/// frames arriving while a previous frame is already queued are skipped instead of decoded and dropped.
pub struct EffectsThread {
    frames: Arc<Latest<(I420Buffer, CameraMask)>>,
    worker: Option<JoinHandle<()>>,
}

impl EffectsThread {
    pub fn spawn(
        settings: Arc<BlurSettings>,
        mut deliver: impl FnMut(I420Buffer) + Send + 'static,
    ) -> std::io::Result<Self> {
        let frames = Arc::new(Latest::default());
        let worker_frames = frames.clone();
        let worker = std::thread::Builder::new()
            .name("camera effects".to_owned())
            .spawn(move || {
                let mut stage = EffectsStage::new(settings);
                while let Some((frame, camera_mask)) = worker_frames.take() {
                    deliver(stage.apply(frame, camera_mask));
                }
            })?;
        Ok(EffectsThread {
            frames,
            worker: Some(worker),
        })
    }

    pub fn submit(&self, frame: I420Buffer) {
        self.submit_with_mask(frame, CameraMask::None);
    }

    pub fn submit_with_mask(&self, frame: I420Buffer, camera_mask: CameraMask) {
        self.frames.put((frame, camera_mask));
    }

    /// Returns `true` (counting a drop) when an unread frame is already waiting for the worker.
    pub fn skip_if_pending(&self) -> bool {
        self.frames.skip_if_unread()
    }

    pub fn dropped(&self) -> u64 {
        self.frames.dropped()
    }
}

impl Drop for EffectsThread {
    fn drop(&mut self) {
        self.frames.close();
        if let Some(worker) = self.worker.take() {
            // Join off the call task; a stuck effects worker must not block hangup.
            std::thread::spawn(move || {
                let _ = worker.join();
            });
        }
    }
}

/// Minimum input dimensions needed by the platform's segmentation backend so downscaling
/// before copying to the mask worker never upscales inside inference.
#[cfg(target_os = "macos")]
const MASK_MIN_DIMENSIONS: (usize, usize) = (512, 288);
#[cfg(not(target_os = "macos"))]
const MASK_MIN_DIMENSIONS: (usize, usize) = (320, 192);

/// Picks the smallest even `(width, height)` below `(source_width, source_height)` that stays at
/// or above `min_dimensions` and yields the exact same [`LumaGrid`] cell dimensions as the source
/// frame so motion-flow propagation matches without resizing or truncation shift.
fn mask_frame_dimensions(
    source_width: u32,
    source_height: u32,
    (min_width, min_height): (usize, usize),
) -> Option<(u32, u32)> {
    let (width, height) = (source_width as usize, source_height as usize);
    let source_factor = (width / GRID_WIDTH).max(1);
    if source_factor <= 1 {
        return None;
    }
    let (grid_width, grid_height) = (width / source_factor, height / source_factor);
    if grid_width * source_factor != width || grid_height * source_factor != height {
        return None;
    }
    for factor in 1..source_factor {
        let target_width = grid_width * factor;
        let target_height = grid_height * factor;
        if target_width < min_width || target_height < min_height {
            continue;
        }
        if !target_width.is_multiple_of(2) || !target_height.is_multiple_of(2) {
            continue;
        }
        let target_factor = (target_width / GRID_WIDTH).max(1);
        if target_factor == factor
            && target_width / target_factor == grid_width
            && target_height / target_factor == grid_height
        {
            return Some((target_width as u32, target_height as u32));
        }
    }
    None
}

fn frame_for_mask(buffer: &I420Buffer) -> I420Buffer {
    if let Some((width, height)) =
        mask_frame_dimensions(buffer.width(), buffer.height(), MASK_MIN_DIMENSIONS)
    {
        return buffer.scale(width as i32, height as i32);
    }
    copy_frame(buffer)
}

fn copy_frame(buffer: &I420Buffer) -> I420Buffer {
    let mut copy = I420Buffer::new(buffer.width(), buffer.height());
    let (source_y, source_u, source_v) = buffer.data();
    let (target_y, target_u, target_v) = copy.data_mut();
    target_y.copy_from_slice(source_y);
    target_u.copy_from_slice(source_u);
    target_v.copy_from_slice(source_v);
    copy
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presenter_mode::PresenterOverlay;

    fn camera_frame() -> I420Buffer {
        let mut frame = I420Buffer::new(64, 36);
        let (y, u, v) = frame.data_mut();
        y.fill(77);
        u.fill(88);
        v.fill(99);
        frame
    }

    fn assert_black(frame: I420Buffer) {
        assert_eq!((frame.width(), frame.height()), (64, 36));
        let (y, u, v) = frame.data();
        assert!(y.iter().all(|&value| value == 16));
        assert!(u.iter().chain(v).all(|&value| value == 128));
    }

    #[derive(Clone, Default)]
    struct TestSegmenter(Arc<std::sync::Mutex<Option<Mask>>>);

    impl crate::blur::MaskInference for TestSegmenter {
        fn infer(&mut self, _: I420Buffer) -> crate::error::Result<Mask> {
            self.0
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| crate::error::Error::Webrtc("inference failed".into()))
        }
    }

    fn frame_until(stage: &mut EffectsStage, ready: impl Fn(&EffectsStage) -> bool) -> I420Buffer {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let frame = stage.apply_i420(camera_frame());
            if ready(stage) {
                return frame;
            }
            assert!(Instant::now() < deadline, "segmenter did not respond");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn inference_errors_hide_the_camera_and_discard_old_edges_until_recovery() {
        let settings = Arc::new(BlurSettings::default());
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_background(true, Some(Arc::new(picture)));
        settings.set_sent_camera(Some(Arc::default()));
        settings.set_presenter_mode(PresenterMode::Standout);
        let model = TestSegmenter::default();
        *model.0.lock().unwrap() = Some(Mask::filled(16, 9, 1.).into_matte());
        let mut stage = EffectsStage::new(settings.clone());
        stage.gpu.disable();
        stage.masks = Some(MaskSource::with_inference(model.clone()));
        let visible = frame_until(&mut stage, |stage| !stage.shown.is_empty());
        assert_eq!(visible.data().0[0], 77);
        assert!(settings.cutout().is_some());

        *model.0.lock().unwrap() = None;
        let hidden = frame_until(&mut stage, |stage| stage.shown.is_empty());
        assert!(hidden.data().0.iter().all(|&y| y > 220));
        assert!(settings.cutout().is_none());
        assert_eq!(stage.apply_i420(camera_frame()).data(), hidden.data());

        *model.0.lock().unwrap() =
            Some(Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_matte());
        let recovered = frame_until(&mut stage, |stage| !stage.shown.is_empty());
        assert_eq!(recovered.data().0[0], 77);
        assert!(
            recovered.data().0[63] > 220,
            "old mask leaked into recovery"
        );
    }

    #[test]
    fn a_blurred_frame_shrinks_to_the_mixer_limit_and_keeps_its_size_without_one() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        settings.set_send_max_fs(4);
        let model = TestSegmenter::default();
        *model.0.lock().unwrap() = Some(Mask::filled(16, 9, 1.).into_matte());
        let mut stage = EffectsStage::new(settings.clone());
        stage.gpu.disable();
        stage.masks = Some(MaskSource::with_inference(model));
        let shrunk = frame_until(&mut stage, |stage| !stage.shown.is_empty());
        assert!(shrunk.width() < 64 && shrunk.height() < 36);
        assert_eq!(shrunk.data().0[0], 77);

        settings.set_send_max_fs(0);
        let full = stage.apply_i420(camera_frame());
        assert_eq!((full.width(), full.height()), (64, 36));
    }

    #[test]
    fn a_pending_background_only_processes_frames_for_a_shared_cutout() {
        let settings = Arc::new(BlurSettings::default());
        settings.wait_for_background();
        settings.set_effects(CameraEffects {
            adjust_brightness: true,
            auto_framing: true,
            soft_focus: true,
            ..CameraEffects::default()
        });
        let mut stage = EffectsStage::new(settings.clone());
        assert_black(stage.apply_i420(camera_frame()));
        assert!(stage.masks.is_none());
        assert_eq!(stage.gamma, GAMMA_NEUTRAL);

        let model = TestSegmenter::default();
        *model.0.lock().unwrap() = Some(Mask::filled(16, 9, 1.));
        stage.masks = Some(MaskSource::with_inference(model.clone()));
        settings.set_sent_camera(Some(Arc::default()));
        settings.set_presenter_mode(PresenterMode::Standout);
        assert_black(frame_until(&mut stage, |_| settings.cutout().is_some()));
        settings.set_presenter_mode(PresenterMode::ContentOnly);
        assert_black(stage.apply_i420(camera_frame()));
        // The old cutout can't uncover the room while the first post-pause
        // result is still in flight.
        let _block_inference = model.0.lock().unwrap();
        settings.set_enabled(true);
        assert_black(stage.apply_i420(camera_frame()));
    }

    #[test]
    fn side_by_side_never_shows_the_room_behind_a_background() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_sent_camera(Some(Arc::default()));
        settings.set_presenter_mode(PresenterMode::SideBySide);
        let mut stage = EffectsStage::new(settings.clone());
        stage.gpu.disable();
        let shared = |settings: &Arc<BlurSettings>| {
            let mut overlay = PresenterOverlay::new(settings.clone());
            let frame = overlay.apply(I420Buffer::new_black(640, 360));
            let stride = frame.strides().0 as usize;
            frame.data().0[180 * stride + 512]
        };
        stage.apply_i420(camera_frame());
        assert_eq!(shared(&settings), 77, "the camera as it is");

        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_background(true, Some(Arc::new(picture)));
        stage.apply(camera_frame(), CameraMask::Missing);
        assert!(shared(&settings) > 220, "covered until the person is found");
        let nobody = Mask::filled(16, 9, 0.).into_tight();
        stage.apply(camera_frame(), CameraMask::Ready(nobody));
        assert!(shared(&settings) > 220, "covered where nobody is");
    }

    #[test]
    fn a_mask_from_the_camera_needs_no_model() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_picture(Some(Arc::new(picture)));
        let mut stage = EffectsStage::new(settings.clone());
        stage.gpu.disable();
        let left_half = || Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_tight();

        let covered = stage.apply(camera_frame(), CameraMask::Missing);
        assert!(covered.data().0.iter().all(|&y| y > 220), "no mask yet");
        let shown = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert_eq!(shown.data().0[0], 77);
        assert!(shown.data().0[63] > 220);
        assert!(stage.masks.is_none(), "our own model stays unloaded");
        assert_eq!(settings.model(), "windows studio effects");

        for _ in 0..STALE_LIMIT {
            let kept = stage.apply(camera_frame(), CameraMask::Missing);
            assert_eq!(kept.data().0[0], 77, "one lost mask does not blink");
        }
        let covered = stage.apply(camera_frame(), CameraMask::Missing);
        assert!(covered.data().0.iter().all(|&y| y > 220));
    }

    #[test]
    fn our_model_takes_over_when_the_camera_stops_sending_masks() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let model = TestSegmenter::default();
        *model.0.lock().unwrap() = Some(Mask::filled(16, 9, 1.));
        let mut stage = EffectsStage::new(settings);
        stage.gpu.disable();
        stage.masks = Some(MaskSource::with_inference(model));
        for _ in 0..MISSING_LIMIT {
            assert_black(stage.apply(camera_frame(), CameraMask::Missing));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while stage.shown.is_empty() {
            assert!(Instant::now() < deadline, "the model did not take over");
            stage.apply(camera_frame(), CameraMask::Missing);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_green_screen_needs_no_model_and_only_counts_with_a_picture() {
        let green = ScreenColor([60, 150, 70]);
        let screen = |columns: usize| {
            let mut buffer = I420Buffer::new(64, 36);
            let (luma, blue, red) = buffer.data_mut();
            luma.fill(77);
            for (plane, value) in [(blue, 95), (red, 96)] {
                for row in plane.chunks_mut(32) {
                    row.fill(128);
                    row[..columns].fill(value);
                }
            }
            buffer
        };
        let settings = Arc::new(BlurSettings::default());
        settings.set_effects(CameraEffects {
            green_screen: true,
            screen_color: Some(green),
            ..CameraEffects::default()
        });
        settings.set_enabled(true);
        let mut stage = EffectsStage::new(settings.clone());
        stage.gpu.disable();
        stage.masks = Some(MaskSource::with_inference(TestSegmenter::default()));
        assert_black(stage.apply(screen(16), CameraMask::None));

        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_picture(Some(Arc::new(picture)));
        let shown = stage.apply(screen(16), CameraMask::None);
        let luma = shown.data().0;
        assert!(luma[4] > 220, "the picture in place of the screen");
        assert_eq!(luma[60], 77);
        assert_eq!(settings.model(), "green screen");

        let covered = stage.apply(screen(0), CameraMask::None);
        assert!(covered.data().0.iter().all(|&y| y > 220), "no screen here");
    }

    #[test]
    fn a_camera_mask_does_not_outlive_the_background() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let mut stage = EffectsStage::new(settings.clone());
        let whole = Mask::filled(16, 9, 1.).into_tight();
        stage.apply(camera_frame(), CameraMask::Ready(whole));
        settings.set_enabled(false);
        stage.apply(camera_frame(), CameraMask::None);
        settings.set_enabled(true);
        assert_black(stage.apply(camera_frame(), CameraMask::Missing));
    }

    #[test]
    fn only_the_background_is_visible_until_the_first_mask() {
        struct Segmenter(Option<std::sync::mpsc::Receiver<()>>);
        impl crate::blur::MaskInference for Segmenter {
            fn infer(&mut self, frame: I420Buffer) -> crate::error::Result<Mask> {
                assert_eq!(
                    frame.data().0[0],
                    77,
                    "segment the camera, not the blackout"
                );
                if let Some(gate) = self.0.take() {
                    gate.recv().unwrap();
                }
                Ok(Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_matte())
            }
        }

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let mut stage = EffectsStage::new(settings.clone());
        let (release, gate) = std::sync::mpsc::channel();
        stage.masks = Some(MaskSource::with_inference(Segmenter(Some(gate))));
        assert_black(stage.apply_i420(camera_frame()));
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_picture(Some(Arc::new(picture)));
        let covered = stage.apply_i420(camera_frame());
        let (y, u, v) = covered.data();
        assert!(y.iter().all(|&value| value > 220));
        assert!(u.iter().chain(v).all(|&value| value == 128));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "mask never arrived");
            let frame = stage.apply_i420(camera_frame());
            let y = frame.data().0;
            assert!(y[63] > 220, "the room must stay covered");
            if y[0] == 77 {
                break;
            }
            assert!(y[0] > 220);
            std::thread::yield_now();
        }
        settings.wait_for_background();
        assert_black(stage.apply_i420(camera_frame()));
    }

    #[test]
    fn a_failed_segmenter_does_not_expose_the_camera_unless_the_user_turns_effects_off() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let mut stage = EffectsStage::new(settings.clone());
        stage.unavailable = true;
        stage.shown = Mask::filled(16, 9, 1.);
        assert_black(stage.apply_i420(camera_frame()));
        settings.set_enabled(false);
        assert_eq!(
            stage.apply_i420(camera_frame()).data(),
            camera_frame().data()
        );
    }

    #[test]
    fn the_defaults_mirror_the_self_view_and_leave_the_stream_untouched() {
        let effects = CameraEffects::default();
        assert!(effects.mirror && !effects.alters_frame() && !effects.needs_mask());
        assert_eq!(effects.soft_focus_strength, 50);
    }

    #[test]
    fn the_effects_survive_a_round_trip_through_the_meta_text() {
        let effects = CameraEffects {
            mirror: false,
            auto_framing: true,
            adjust_brightness: true,
            soft_focus: true,
            soft_focus_strength: 80,
            green_screen: true,
            screen_color: Some(ScreenColor([12, 200, 7])),
        };
        assert_eq!(CameraEffects::from_meta(&effects.to_meta()), effects);
        assert_eq!(CameraEffects::from_meta(""), CameraEffects::default());
        assert_eq!(
            CameraEffects::from_meta("strength=900,junk").soft_focus_strength,
            SOFT_FOCUS_DEFAULT
        );
    }

    #[test]
    fn only_framing_and_soft_focus_need_the_segmenter() {
        let framing = CameraEffects {
            auto_framing: true,
            ..CameraEffects::default()
        };
        let brightness = CameraEffects {
            adjust_brightness: true,
            ..CameraEffects::default()
        };
        assert!(framing.needs_mask() && framing.alters_frame());
        assert!(!brightness.needs_mask() && brightness.alters_frame());
    }

    #[test]
    fn an_idle_stage_hands_the_frame_back_untouched() {
        let settings = Arc::new(BlurSettings::default());
        let mut stage = EffectsStage::new(settings.clone());
        let mut buffer = I420Buffer::new(64, 36);
        buffer.data_mut().0.fill(77);
        let out = stage.apply_i420(buffer);
        assert!(out.data().0.iter().all(|&value| value == 77));
        settings.set_effects(CameraEffects {
            adjust_brightness: true,
            ..CameraEffects::default()
        });
        let mut dark = I420Buffer::new(64, 36);
        dark.data_mut().0.fill(30);
        let mut brightened = stage.apply_i420(dark);
        for _ in 0..200 {
            let mut again = I420Buffer::new(64, 36);
            again.data_mut().0.fill(30);
            brightened = stage.apply_i420(again);
        }
        assert!(brightened.data().0[0] > 30);
    }

    #[test]
    fn the_effects_thread_never_holds_capture_back_and_delivers_the_newest_frame() {
        let delivered = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = delivered.clone();
        let effects = EffectsThread::spawn(
            Arc::new(BlurSettings::default()),
            move |frame: I420Buffer| {
                std::thread::sleep(Duration::from_millis(40));
                sink.lock().unwrap().push(frame.data().0[0]);
            },
        )
        .expect("thread starts");
        let started = Instant::now();
        for marker in 1..=30u8 {
            let mut frame = I420Buffer::new(4, 4);
            frame.data_mut().0.fill(marker);
            effects.submit(frame);
        }
        assert!(started.elapsed() < Duration::from_millis(30));
        let deadline = Instant::now() + Duration::from_secs(5);
        while delivered.lock().unwrap().last() != Some(&30) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let seen = delivered.lock().unwrap().clone();
        assert_eq!(seen.last(), Some(&30));
        assert!(seen.len() < 30 && effects.dropped() > 0, "{seen:?}");
    }

    fn timed<T>(label: &str, mut work: impl FnMut() -> T) -> f64 {
        let runs = 20;
        let started = Instant::now();
        for _ in 0..runs {
            std::hint::black_box(work());
        }
        let millis = started.elapsed().as_secs_f64() * 1000. / f64::from(runs);
        eprintln!("{label}: {millis:.2} ms per 720p frame");
        millis
    }

    #[test]
    #[ignore = "timing, run with --release --ignored --nocapture"]
    fn every_effect_stays_inside_the_frame_budget_at_720p() {
        let mut buffer = I420Buffer::new(1280, 720);
        buffer
            .data_mut()
            .0
            .iter_mut()
            .enumerate()
            .for_each(|(index, value)| *value = (index % 200) as u8 + 20);
        let mask = crate::mask::Mask::from_fn(256, 144, |x, y| {
            if ((x - 0.5) * (x - 0.5)) / 0.04 + ((y - 0.5) * (y - 0.5)) / 0.09 <= 1. {
                1.
            } else {
                0.
            }
        });
        let crop = crate::framing::Crop {
            center_x: 0.5,
            center_y: 0.5,
            zoom: 1.6,
        };
        let total = [
            timed("brightness", || {
                let mut copy = I420Buffer::new(1280, 720);
                apply_table(copy.data_mut().0, 1280, 1280, 720, &gamma_table(0.7));
            }),
            timed("soft focus", || {
                let mut copy = I420Buffer::new(1280, 720);
                soften_luma(copy.data_mut().0, 1280, 1280, 720, &mask, 100);
            }),
            timed("frame copy", || copy_frame(&buffer)),
            timed("subject", || {
                find_subject(&mask.values, mask.width, mask.height)
            }),
            timed("crop and scale", || crop_and_scale(&buffer, &crop)),
        ]
        .iter()
        .sum::<f64>();
        eprintln!("sum without segmentation: {total:.2} ms");
        assert!(total < 33.);
    }

    #[derive(Clone)]
    struct FakeClock {
        base: Instant,
        offset: Arc<std::sync::Mutex<Duration>>,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                base: Instant::now(),
                offset: Arc::new(std::sync::Mutex::new(Duration::ZERO)),
            }
        }

        fn advance(&self, duration: Duration) {
            *self.offset.lock().unwrap() += duration;
        }
    }

    impl crate::gpu_compositor::CompositorClock for FakeClock {
        fn now(&self) -> Instant {
            self.base + *self.offset.lock().unwrap()
        }
    }

    struct FakeCompositorState {
        open_calls: usize,
        compose_calls: usize,
        poll_calls: usize,
        mark_failed_calls: usize,
        open_results:
            std::collections::VecDeque<Result<(), crate::gpu_compositor::GpuComposeError>>,
        compose_results:
            std::collections::VecDeque<Result<u8, crate::gpu_compositor::GpuComposeError>>,
        poll_results: std::collections::VecDeque<
            Result<crate::gpu_compositor::GpuPollStatus, crate::gpu_compositor::GpuComposeError>,
        >,
    }

    impl Default for FakeCompositorState {
        fn default() -> Self {
            Self {
                open_calls: 0,
                compose_calls: 0,
                poll_calls: 0,
                mark_failed_calls: 0,
                open_results: std::collections::VecDeque::new(),
                compose_results: std::collections::VecDeque::new(),
                poll_results: std::collections::VecDeque::new(),
            }
        }
    }

    #[derive(Clone, Default)]
    struct FakeGpuFactory {
        state: Arc<std::sync::Mutex<FakeCompositorState>>,
    }

    struct FakeGpuCompositor {
        info: crate::gpu_compositor::GpuOpenInfo,
        state: Arc<std::sync::Mutex<FakeCompositorState>>,
    }

    impl crate::gpu_compositor::GpuCompositor for FakeGpuCompositor {
        fn open_info(&self) -> &crate::gpu_compositor::GpuOpenInfo {
            &self.info
        }

        fn compose(
            &mut self,
            buffer: &mut I420Buffer,
            _mask: &Mask,
            _backdrop: crate::composite::Backdrop,
        ) -> Result<(), crate::gpu_compositor::GpuComposeError> {
            let mut state = self.state.lock().unwrap();
            state.compose_calls += 1;
            let next = state.compose_results.pop_front().unwrap_or(Ok(200));
            drop(state);
            match next {
                Ok(marker) => {
                    buffer.data_mut().0.fill(marker);
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }

        fn poll_in_flight(
            &mut self,
        ) -> Result<crate::gpu_compositor::GpuPollStatus, crate::gpu_compositor::GpuComposeError>
        {
            let mut state = self.state.lock().unwrap();
            state.poll_calls += 1;
            state
                .poll_results
                .pop_front()
                .unwrap_or(Ok(crate::gpu_compositor::GpuPollStatus::Ready))
        }

        fn mark_failed(&self) {
            self.state.lock().unwrap().mark_failed_calls += 1;
        }
    }

    impl crate::gpu_compositor::GpuCompositorFactory for FakeGpuFactory {
        fn open(
            &self,
        ) -> Result<
            Box<dyn crate::gpu_compositor::GpuCompositor>,
            crate::gpu_compositor::GpuComposeError,
        > {
            let mut state = self.state.lock().unwrap();
            state.open_calls += 1;
            let next = state.open_results.pop_front().unwrap_or(Ok(()));
            drop(state);
            next?;
            Ok(Box::new(FakeGpuCompositor {
                info: crate::gpu_compositor::GpuOpenInfo {
                    adapter_name: "Fake GPU".into(),
                    reused: false,
                },
                state: self.state.clone(),
            }))
        }
    }

    #[test]
    fn steady_state_gpu_composition_uses_injected_compositor_and_marks_gpu() {
        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        let clock = Arc::new(FakeClock::new());
        let mut stage = EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock);
        let mask = Mask::filled(16, 9, 1.).into_tight();

        let first = stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(settings.composed_on_gpu());
        assert!(first.data().0.iter().all(|&y| y == 200));

        let second = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(second.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.compose_calls, 2);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn in_flight_timeout_polls_non_blocking_and_resumes_immediately_when_ready_within_two_seconds()
    {
        use crate::gpu_compositor::{GpuComposeError, GpuPollStatus};

        let settings = Arc::new(BlurSettings::default());
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_background(true, Some(Arc::new(picture)));
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            state
                .compose_results
                .push_back(Err(GpuComposeError::Timeout));
            state.poll_results.push_back(Ok(GpuPollStatus::Pending));
            state.poll_results.push_back(Ok(GpuPollStatus::Pending));
            state.poll_results.push_back(Ok(GpuPollStatus::Ready));
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let left_half = || Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_tight();

        // Frame 1 times out on GPU -> CPU fallback, in-flight tracked.
        let frame1 = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(frame1.data().0[0], 77);
        assert!(frame1.data().0[63] > 220);

        // Frame 2 at +500ms: still pending -> CPU fallback, no extra compose submission.
        clock.advance(Duration::from_millis(500));
        let frame2 = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(frame2.data().0[0], 77);

        // Frame 3 at +2000ms (at the 2s boundary): still pending -> CPU fallback, not in cooldown.
        clock.advance(Duration::from_millis(1500));
        let frame3 = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(frame3.data().0[0], 77);
        assert_eq!(factory.state.lock().unwrap().compose_calls, 1);

        // Frame 4 at +2000ms: poll reports Ready -> immediately resumes GPU compositing.
        let frame4 = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(settings.composed_on_gpu());
        assert!(frame4.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.poll_calls, 3);
        assert_eq!(state.compose_calls, 2);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn hung_in_flight_submission_beyond_two_seconds_enters_cooldown_without_marking_failed() {
        use crate::gpu_compositor::{GpuComposeError, GpuPollStatus};

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            state
                .compose_results
                .push_back(Err(GpuComposeError::Timeout));
            state.poll_results.push_back(Ok(GpuPollStatus::Pending));
            state.poll_results.push_back(Ok(GpuPollStatus::Ready));
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        // Frame 1 times out at t=0.
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());

        // Frame 2 at +2001ms: still pending -> exceeds 2s -> enters 15s Cooldown without mark_failed.
        clock.advance(Duration::from_millis(2001));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 0);

        // Frame 3 at +10s during cooldown: CPU fallback without polling or composing on GPU.
        clock.advance(Duration::from_secs(10));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().poll_calls, 1);
        assert_eq!(factory.state.lock().unwrap().compose_calls, 1);

        // Frame 4 at +15s after entering cooldown: Probe Frame runs and recovers to Active.
        clock.advance(Duration::from_secs(5));
        let recovered = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.poll_calls, 2);
        assert_eq!(state.compose_calls, 2);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn layout_error_falls_back_to_cpu_without_counting_toward_timeouts() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_background(true, Some(Arc::new(picture)));
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            // 2 timeouts + 1 Layout error must NOT hit the 3-timeout cooldown limit.
            state
                .compose_results
                .push_back(Err(GpuComposeError::Timeout));
            state
                .compose_results
                .push_back(Err(GpuComposeError::Timeout));
            state
                .compose_results
                .push_back(Err(GpuComposeError::Layout));
            // Next frame succeeds on GPU and resets the consecutive timeout streak.
            state.compose_results.push_back(Ok(200));
            // 3 consecutive separate timeouts then enter Cooldown without marking failed.
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            // Probe after 15s cooldown succeeds.
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let left_half = || Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_tight();

        for _ in 0..2 {
            let fallback = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
            assert!(!settings.composed_on_gpu());
            assert_eq!(fallback.data().0[0], 77);
            assert!(fallback.data().0[63] > 220);
        }

        let layout_fallback = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(layout_fallback.data().0[0], 77);
        assert!(layout_fallback.data().0[63] > 220);

        let recovered = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));

        for _ in 0..3 {
            let fallback = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
            assert!(!settings.composed_on_gpu());
            assert_eq!(fallback.data().0[0], 77);
        }

        // During 15s cooldown, subsequent frames stay on CPU without calling the GPU again.
        let during_cooldown = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(during_cooldown.data().0[0], 77);
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 0);
        assert_eq!(factory.state.lock().unwrap().compose_calls, 7);

        // After 15s cooldown expires, Probe Frame recovers immediately.
        clock.advance(Duration::from_secs(15));
        let probed = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(settings.composed_on_gpu());
        assert!(probed.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.compose_calls, 8);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn exponential_cooldown_backs_off_15_30_60_and_rebuilds_device_after_three_failed_probes() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            // 3 consecutive timeouts enter Cooldown #1 (15s).
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            // Probe #1 (at +15s), Probe #2 (at +30s), Probe #3 (at +60s) all time out.
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            // Probe #4 (at +60s cap) opens a fresh device and succeeds.
            state.compose_results.push_back(Ok(200));
            // 3 more timeouts verify cooldown tier was reset back to 15s.
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        // Enter Cooldown #1 (15s).
        for _ in 0..3 {
            stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
            assert!(!settings.composed_on_gpu());
        }
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 0);

        // Just before 15s: still in cooldown.
        clock.advance(Duration::from_millis(14_999));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert_eq!(factory.state.lock().unwrap().compose_calls, 3);

        // At 15s: Probe #1 times out -> Cooldown #2 (30s), still no mark_failed.
        clock.advance(Duration::from_millis(1));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().compose_calls, 4);
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 0);

        // Just before +30s: still in cooldown.
        clock.advance(Duration::from_millis(29_999));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert_eq!(factory.state.lock().unwrap().compose_calls, 4);

        // At +30s: Probe #2 times out -> Cooldown #3 (60s), still no mark_failed.
        clock.advance(Duration::from_millis(1));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().compose_calls, 5);
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 0);

        // Just before +60s: still in cooldown.
        clock.advance(Duration::from_millis(59_999));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert_eq!(factory.state.lock().unwrap().compose_calls, 5);

        // At +60s: Probe #3 times out -> 3rd failed probe marks Shared GPU Context failed!
        clock.advance(Duration::from_millis(1));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().compose_calls, 6);
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 1);
        assert_eq!(factory.state.lock().unwrap().open_calls, 1);

        // Just before +60s cap: still in cooldown, no reopen yet.
        clock.advance(Duration::from_millis(59_999));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert_eq!(factory.state.lock().unwrap().open_calls, 1);

        // At +60s cap: Probe #4 opens a fresh GPU device and recovers to Active.
        clock.advance(Duration::from_millis(1));
        let recovered = stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));
        assert_eq!(factory.state.lock().unwrap().open_calls, 2);
        assert_eq!(factory.state.lock().unwrap().compose_calls, 7);

        // Verify backoff tier reset to 15s after probe success.
        for _ in 0..3 {
            stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
            assert!(!settings.composed_on_gpu());
        }
        clock.advance(Duration::from_secs(15));
        let recovered_again = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(recovered_again.data().0.iter().all(|&y| y == 200));
    }

    #[test]
    fn busy_error_falls_back_to_cpu_without_counting_toward_timeouts_or_disabling_gpu() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_background(true, Some(Arc::new(picture)));
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            // 2 timeouts followed by 7 consecutive Busy frames (>5) must NOT enter cooldown or mark failed.
            for _ in 0..2 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            for _ in 0..7 {
                state.compose_results.push_back(Err(GpuComposeError::Busy));
            }
            // Subsequent GPU frame still composes on GPU.
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage = EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock);
        let left_half = || Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_tight();

        for _ in 0..9 {
            let fallback = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
            assert!(!settings.composed_on_gpu());
            assert_eq!(fallback.data().0[0], 77);
            assert!(fallback.data().0[63] > 220);
        }

        let recovered = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.compose_calls, 10);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn disabled_gpu_compositor_stays_permanently_on_cpu() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        let picture = crate::background::BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        settings.set_background(true, Some(Arc::new(picture)));
        let factory = Arc::new(FakeGpuFactory::default());
        factory
            .state
            .lock()
            .unwrap()
            .open_results
            .push_back(Err(GpuComposeError::Disabled));
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let left_half = || Mask::from_fn(16, 9, |x, _| if x < 0.5 { 1. } else { 0. }).into_tight();

        for _ in 0..3 {
            let frame = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
            assert!(!settings.composed_on_gpu());
            assert_eq!(frame.data().0[0], 77);
            assert!(frame.data().0[63] > 220);
        }

        // Neither long elapsed time nor toggling background off->on retries when Disabled.
        clock.advance(Duration::from_secs(120));
        settings.set_enabled(false);
        stage.apply(camera_frame(), CameraMask::None);
        settings.set_enabled(true);
        let after_toggle = stage.apply(camera_frame(), CameraMask::Ready(left_half()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(after_toggle.data().0[0], 77);

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.compose_calls, 0);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn no_adapter_retries_after_cooldown_and_recovers() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            state
                .open_results
                .push_back(Err(GpuComposeError::NoAdapter("transient".into())));
            state.open_results.push_back(Ok(()));
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        // First open fails with NoAdapter -> CPU fallback + 15s Cooldown.
        let first = stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(first.data().0[0], 77);
        assert_eq!(factory.state.lock().unwrap().open_calls, 1);

        // During cooldown (+14s): does not retry open.
        clock.advance(Duration::from_secs(14));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().open_calls, 1);

        // At +15s: retries open, succeeds, and composes on GPU.
        clock.advance(Duration::from_secs(1));
        let recovered = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 2);
        assert_eq!(state.compose_calls, 1);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn device_error_marks_failed_enters_cooldown_and_rebuilds_on_next_probe() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            state
                .compose_results
                .push_back(Err(GpuComposeError::Device("lost".into())));
            state.compose_results.push_back(Ok(200));
            // Also verify Device fault during poll_in_flight triggers immediate rebuild.
            state
                .compose_results
                .push_back(Err(GpuComposeError::Timeout));
            state
                .poll_results
                .push_back(Err(GpuComposeError::Device("lost while polling".into())));
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        let first = stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(first.data().0[0], 77);
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 1);

        // During cooldown (+10s): CPU fallback without reopening.
        clock.advance(Duration::from_secs(10));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().open_calls, 1);

        // At +15s: opens a fresh GPU device and succeeds.
        clock.advance(Duration::from_secs(5));
        let rebuilt = stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(settings.composed_on_gpu());
        assert!(rebuilt.data().0.iter().all(|&y| y == 200));
        assert_eq!(factory.state.lock().unwrap().open_calls, 2);

        // Timeout followed by Device fault on poll_in_flight also marks failed & rebuilds.
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().mark_failed_calls, 2);

        clock.advance(Duration::from_secs(15));
        let rebuilt_again = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(rebuilt_again.data().0.iter().all(|&y| y == 200));
        assert_eq!(factory.state.lock().unwrap().open_calls, 3);
    }

    #[test]
    fn toggling_background_off_and_on_cancels_active_cooldown_immediately() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        // Enter 15s Cooldown via 3 consecutive timeouts.
        for _ in 0..3 {
            stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
            assert!(!settings.composed_on_gpu());
        }

        // At +1s: still in cooldown.
        clock.advance(Duration::from_secs(1));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().compose_calls, 3);

        // User turns background off, then back on -> cancels cooldown immediately at +1s.
        settings.set_enabled(false);
        stage.apply(camera_frame(), CameraMask::None);
        settings.set_enabled(true);
        let recovered = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.compose_calls, 4);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn toggling_background_off_and_on_between_frames_cancels_cooldown_immediately() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        // Enter 15s Cooldown via 3 consecutive timeouts.
        for _ in 0..3 {
            stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
            assert!(!settings.composed_on_gpu());
        }

        // At +1s: still in cooldown.
        clock.advance(Duration::from_secs(1));
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        assert!(!settings.composed_on_gpu());
        assert_eq!(factory.state.lock().unwrap().compose_calls, 3);

        // User toggles background off and back on between two frames (no intermediate frame).
        settings.set_enabled(false);
        settings.set_enabled(true);
        let recovered = stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert!(settings.composed_on_gpu());
        assert!(recovered.data().0.iter().all(|&y| y == 200));

        let state = factory.state.lock().unwrap();
        assert_eq!(state.open_calls, 1);
        assert_eq!(state.compose_calls, 4);
        assert_eq!(state.mark_failed_calls, 0);
    }

    #[test]
    fn effects_stage_emits_compositor_events_and_records_gpu_steps() {
        use crate::gpu_compositor::GpuComposeError;

        let settings = Arc::new(BlurSettings::default());
        settings.set_enabled(true);
        let factory = Arc::new(FakeGpuFactory::default());
        {
            let mut state = factory.state.lock().unwrap();
            state.compose_results.push_back(Ok(200));
            for _ in 0..3 {
                state
                    .compose_results
                    .push_back(Err(GpuComposeError::Timeout));
            }
            state.compose_results.push_back(Ok(200));
        }
        let clock = Arc::new(FakeClock::new());
        let mut stage =
            EffectsStage::with_gpu_compositor(settings.clone(), factory.clone(), clock.clone());
        let mask = Mask::filled(16, 9, 1.).into_tight();

        // 1. Steady-state GPU frame emits active event and records GPU compose steps.
        stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        let gpu_summary = settings
            .take_steps_summary()
            .expect("GPU compose must record step timings");
        assert!(
            gpu_summary.contains("compose=gpu") && gpu_summary.contains("gpu="),
            "expected GPU summary, got: {gpu_summary}"
        );
        assert_eq!(
            settings.drain_compositor_events(),
            vec!["active on Fake GPU (opened)".to_owned()]
        );

        // 2. 3 timeouts emit timeout fallback + cooldown entered, and record CPU steps.
        for _ in 0..3 {
            stage.apply(camera_frame(), CameraMask::Ready(mask.clone()));
        }
        let cpu_summary = settings
            .take_steps_summary()
            .expect("CPU fallback must record step timings");
        assert!(
            cpu_summary.contains("compose=cpu"),
            "expected CPU summary, got: {cpu_summary}"
        );
        let events = settings.drain_compositor_events();
        assert_eq!(events.len(), 2, "expected timeout + cooldown: {events:?}");
        assert!(events[0].contains("timed out"), "{events:?}");
        assert!(
            events[1].contains("cooldown 15s") && events[1].contains("3 consecutive timeouts"),
            "{events:?}"
        );

        // 3. Recovery after 15s emits recovered event.
        clock.advance(Duration::from_secs(15));
        stage.apply(camera_frame(), CameraMask::Ready(mask));
        assert_eq!(
            settings.drain_compositor_events(),
            vec!["recovered on Fake GPU".to_owned()]
        );
    }

    #[test]
    fn a_matting_mask_keeps_its_edge_method_when_the_person_moves() {
        let tex = |column: isize, row: isize| {
            let hash = (column.wrapping_mul(73_856_093) ^ row.wrapping_mul(19_349_663))
                .rem_euclid(97) as f32;
            40. + hash * 1.5
        };
        let frame = |shift: isize| {
            let mut buffer = I420Buffer::new(160, 90);
            let stride = buffer.strides().0 as usize;
            let (plane_y, plane_u, plane_v) = buffer.data_mut();
            for row in 0..90isize {
                for column in 0..160isize {
                    let person =
                        (60 + shift..100 + shift).contains(&column) && (20..80).contains(&row);
                    let value = if person {
                        60. + tex(column - shift, row)
                    } else {
                        tex(column / 3, row / 3)
                    };
                    plane_y[row as usize * stride + column as usize] = value as u8;
                }
            }
            plane_u.fill(128);
            plane_v.fill(128);
            buffer
        };
        let mask = Mask::from_fn(160, 90, |x, y| {
            let column = (x * 160.) as isize;
            let row = (y * 90.) as isize;
            if (60..100).contains(&column) && (20..80).contains(&row) {
                1.
            } else {
                0.
            }
        })
        .into_matte();
        let settings = Arc::new(BlurSettings::default());
        let model = TestSegmenter::default();
        *model.0.lock().unwrap() = Some(mask);
        let mut stage = EffectsStage::new(settings);
        stage.gpu.disable();
        stage.masks = Some(MaskSource::with_inference(model));
        let reference = frame(0);
        let moved = frame(6);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !stage.refresh_mask(&reference, false) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stage.shown.matte);
        stage.refresh_mask(&moved, false);
        assert!(stage.shown.matte);
    }

    #[test]
    fn cross_mode_blend_preserves_outgoing_soft_matte_alpha() {
        let outgoing_mask = Mask::filled(320, 192, 0.25).into_matte();
        let incoming_mask = Mask::filled(256, 144, 0.);
        let mut buffer = I420Buffer::new(320, 192);
        let (plane_y, plane_u, plane_v) = buffer.data_mut();
        plane_y.fill(120);
        plane_u.fill(128);
        plane_v.fill(128);
        let mut outgoing = outgoing_mask;
        let mut incoming = incoming_mask;
        tighten_edges(&mut outgoing);
        tighten_edges(&mut incoming);
        let planes = Planes::of(&buffer);
        let outgoing_matte = refine(&outgoing, planes);
        let incoming_matte = refine(&incoming, planes);
        let at_start = blend_mattes(&outgoing_matte, &incoming_matte, 0.);
        let at_mid = blend_mattes(&outgoing_matte, &incoming_matte, 0.5);
        let at_end = blend_mattes(&outgoing_matte, &incoming_matte, 1.);
        assert_eq!(at_start.alpha[0], 64);
        assert_eq!(at_mid.alpha[0], 32);
        assert_eq!(at_end.alpha[0], 0);
    }

    /// The worker measures the scaled frame and the stage the whole one, so both must see the
    /// same picture: a difference would look like movement and let the mask drift.
    #[test]
    fn the_scaled_frame_measures_like_the_whole_one() {
        let textured = |shift: usize| {
            let (width, height) = (1280, 720);
            let mut frame = I420Buffer::new(width, height);
            let (plane, _, _) = frame.data_mut();
            for (at, value) in plane.iter_mut().enumerate() {
                let (x, y) = (at % width as usize + shift, at / width as usize);
                let wave = (x as f32 / 37.).sin() + (y as f32 / 23.).cos();
                *value = (128. + 50. * wave) as u8;
            }
            frame
        };
        let difference = |a: &LumaGrid, b: &LumaGrid| {
            let pairs = a.values.iter().zip(&b.values);
            pairs.map(|(a, b)| (a - b).abs()).fold(0., f32::max)
        };
        let still = textured(0);
        let whole = LumaGrid::of(&still);
        let scaled = LumaGrid::of(&frame_for_mask(&still));
        assert!(difference(&whole, &scaled) < 2.);
        let moved = LumaGrid::of(&textured(16));
        assert!(difference(&whole, &moved) > 10.);
        assert!((difference(&whole, &moved) - difference(&scaled, &moved)).abs() < 2.);
    }

    #[test]
    fn frame_for_mask_downscales_hd_frames_while_preserving_luma_grid_dimensions() {
        for (width, height) in [(1920, 1080), (1280, 720), (640, 480), (64, 36)] {
            let source = I420Buffer::new(width, height);
            let reduced = frame_for_mask(&source);
            let source_grid = LumaGrid::of(&source);
            let reduced_grid = LumaGrid::of(&reduced);
            assert_eq!(
                (reduced_grid.width, reduced_grid.height),
                (source_grid.width, source_grid.height),
                "grid dimensions must match for {width}x{height}"
            );
            assert_eq!(reduced.width() % 2, 0);
            assert_eq!(reduced.height() % 2, 0);
        }
        assert_eq!(
            mask_frame_dimensions(1920, 1080, (320, 192)),
            Some((480, 270))
        );
        assert_eq!(
            mask_frame_dimensions(1280, 720, (320, 192)),
            Some((480, 270))
        );
        assert_eq!(
            mask_frame_dimensions(1280, 720, (512, 288)),
            Some((640, 360))
        );
        assert_eq!(
            mask_frame_dimensions(640, 480, (320, 192)),
            Some((320, 240))
        );
        assert_eq!(mask_frame_dimensions(640, 480, (512, 288)), None);
        assert_eq!(mask_frame_dimensions(1366, 768, (320, 192)), None);
    }
}
