use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use libwebrtc::native::yuv_helper::i420_to_abgr;
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::background::BackgroundPicture;
use crate::camera::i420_from_rgba;
use crate::composite::{Backdrop, PicturePlanes, composite};
use crate::effects::CameraEffects;
use crate::error::Result;
use crate::green_screen::ScreenColor;
use crate::latest::Latest;
use crate::mask::Mask;
use crate::matte::{Matte, Planes, refine};
use crate::motion::{LumaGrid, estimate, propagate, warp};
use crate::presenter_mode::{Cutout, PresenterMode};
use crate::segmentation::{LadderSegmenter, PreferredSegmenter};

const CHANNELS: usize = 4;
const FOLLOW_TIME_CONSTANT: Duration = Duration::from_millis(20);
const LOSS_TIME_CONSTANT: Duration = Duration::from_millis(250);
const STILL_FLIP_TIME_CONSTANT: Duration = Duration::from_millis(200);
const LOSS_HOLD_CAP: Duration = Duration::from_millis(150);
const ESTABLISHED_TIME_CONSTANT: Duration = Duration::from_secs(1);
const ESTABLISHED: f32 = 0.4;
const PERSON: f32 = 0.5;
const STILL_LUMA: f32 = 3.;
const FLIP: f32 = 0.25;
const MODEL_CROSSFADE: Duration = Duration::from_millis(300);
/// A frame waits for its own mask while the model and the rest of the effect fit into this,
/// a little less than one frame at 30 fps.
const FRAME_BUDGET: Duration = Duration::from_millis(28);
const MASK_WAIT: Duration = Duration::from_millis(30);
const SLOW_INFERENCE: Duration = Duration::from_millis(22);
const VERY_SLOW_INFERENCE: Duration = Duration::from_millis(45);

pub fn compose_i420(buffer: &mut I420Buffer, mask: &Mask) {
    let matte = refine(mask, Planes::of(buffer));
    composite(buffer, &matte, Backdrop::Blur);
}

fn through_i420(rgba: &mut [u8], width: usize, height: usize, apply: impl FnOnce(&mut I420Buffer)) {
    let mut buffer = i420_from_rgba(rgba, width as u32, height as u32);
    apply(&mut buffer);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data();
    i420_to_abgr(
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        rgba,
        (width * CHANNELS) as u32,
        width as i32,
        height as i32,
    );
}

/// Keeps the person (mask near 1) sharp and replaces the rest with a blurred copy.
pub fn compose(rgba: &mut [u8], width: usize, height: usize, mask: &Mask) {
    through_i420(rgba, width, height, |buffer| compose_i420(buffer, mask));
}

pub fn compose_image(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    matte: &Matte,
    picture: &PicturePlanes,
) {
    through_i420(rgba, width, height, |buffer| {
        composite(buffer, matte, Backdrop::Picture(picture))
    });
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum BackgroundMode {
    #[default]
    Off,
    Pending,
    Enabled,
}

#[derive(Default)]
struct Background {
    mode: BackgroundMode,
    picture: Option<Arc<BackgroundPicture>>,
    request: u64,
}

impl Background {
    /// Returns `true` when background transitions from non-`Enabled` to `Enabled`.
    fn set_enabled(&mut self, enabled: bool) -> bool {
        let was_enabled = self.mode == BackgroundMode::Enabled;
        self.mode = if enabled {
            BackgroundMode::Enabled
        } else {
            BackgroundMode::Off
        };
        enabled && !was_enabled
    }

    fn wait(&mut self) {
        self.request += 1;
        self.mode = BackgroundMode::Pending;
        self.picture = None;
    }
}

pub(crate) struct PictureLoad {
    settings: Weak<BlurSettings>,
    request: u64,
}

impl PictureLoad {
    /// Ignore obsolete failures as well as pictures. Check and install under
    /// one lock so a newer choice can't slip between the two.
    pub(crate) fn finish(self, picture: Result<BackgroundPicture>) -> Result<()> {
        let Some(settings) = self.settings.upgrade() else {
            return Ok(());
        };
        let mut background = settings.background.lock().expect("background lock");
        if background.mode == BackgroundMode::Pending && background.request == self.request {
            background.picture = Some(Arc::new(picture?));
            background.mode = BackgroundMode::Enabled;
            settings
                .background_activation
                .fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Time the background spent per step, summed over `frames`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct EffectSteps {
    pub frames: u32,
    pub gpu_frames: u32,
    /// Taking the newest mask and moving it to the current frame.
    pub mask: Duration,
    /// Snapping the mask to the edges of the picture (CPU path).
    pub matte: Duration,
    /// Blurring or replacing the background (CPU path).
    pub background: Duration,
    /// Combined matte and background compose time on the GPU.
    pub gpu_compose: Duration,
}

impl EffectSteps {
    fn summary(&self, inference: Duration, composed_on_gpu: bool) -> Option<String> {
        if self.frames == 0 {
            return None;
        }
        let each = |total: Duration, count: u32| {
            if count == 0 {
                0.0
            } else {
                total.as_secs_f64() * 1000. / f64::from(count)
            }
        };
        if composed_on_gpu {
            Some(format!(
                " effects compose=gpu mask={:.1}ms gpu={:.1}ms inference={:.1}ms",
                each(self.mask, self.frames),
                each(self.gpu_compose, self.gpu_frames),
                inference.as_secs_f64() * 1000.
            ))
        } else {
            let cpu_frames = self.frames.saturating_sub(self.gpu_frames);
            Some(format!(
                " effects compose=cpu mask={:.1}ms matte={:.1}ms background={:.1}ms inference={:.1}ms",
                each(self.mask, self.frames),
                each(self.matte, cpu_frames),
                each(self.background, cpu_frames),
                inference.as_secs_f64() * 1000.
            ))
        }
    }
}

const MAX_COMPOSITOR_EVENTS: usize = 64;

/// Shared between the UI command and the camera thread.
#[derive(Default)]
pub struct BlurSettings {
    background: Mutex<Background>,
    background_activation: AtomicU64,
    light_blur: AtomicBool,
    presenter_mode: Mutex<PresenterMode>,
    average_micros: AtomicU32,
    steps: Mutex<EffectSteps>,
    inference_micros: AtomicU64,
    effects: Mutex<CameraEffects>,
    cutout: Mutex<Option<Arc<Cutout>>>,
    /// Whether the sink of the camera the others see is closed. `None` while they see none.
    sent_camera: Mutex<Option<Arc<AtomicBool>>>,
    model: Mutex<&'static str>,
    unavailable: AtomicBool,
    composed_on_gpu: AtomicBool,
    compositor_events: Mutex<VecDeque<String>>,
    send_max_fs: AtomicU32,
}

impl BlurSettings {
    pub fn mark_unavailable(&self) {
        self.unavailable.store(true, Ordering::Relaxed);
    }

    pub fn take_unavailable(&self) -> bool {
        self.unavailable.swap(false, Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        let mut background = self.background.lock().expect("background lock");
        if background.set_enabled(enabled) {
            self.background_activation.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_background(&self, enabled: bool, picture: Option<Arc<BackgroundPicture>>) {
        let mut background = self.background.lock().expect("background lock");
        background.picture = picture;
        if background.set_enabled(enabled) {
            self.background_activation.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Monotonic counter incremented each time background transitions into `Enabled`.
    pub(crate) fn background_activation(&self) -> u64 {
        self.background_activation.load(Ordering::Relaxed)
    }

    pub fn wait_for_background(&self) {
        self.background.lock().expect("background lock").wait();
    }

    pub(crate) fn begin_picture_load(self: &Arc<Self>) -> PictureLoad {
        let mut background = self.background.lock().expect("background lock");
        background.wait();
        PictureLoad {
            settings: Arc::downgrade(self),
            request: background.request,
        }
    }

    pub(crate) fn background(&self) -> BackgroundMode {
        self.background.lock().expect("background lock").mode
    }

    pub fn enabled(&self) -> bool {
        self.background() != BackgroundMode::Off
    }

    pub fn set_presenter_mode(&self, mode: PresenterMode) {
        let before = std::mem::replace(
            &mut *self.presenter_mode.lock().expect("presenter mode lock"),
            mode,
        );
        if before != mode {
            self.set_cutout(None);
        }
    }

    /// Whether anything needs to know where the person is.
    pub fn wants_mask(&self) -> bool {
        self.presenter_mode().cuts_out()
            || self.background() != BackgroundMode::Off
            || self.effects().needs_mask()
    }

    pub fn presenter_mode(&self) -> PresenterMode {
        *self.presenter_mode.lock().expect("presenter mode lock")
    }

    pub fn set_cutout(&self, cutout: Option<Arc<Cutout>>) {
        *self.cutout.lock().expect("cutout lock") = cutout;
    }

    /// Only a camera that the others see may show in the shared content. `closed` turns true as
    /// soon as the user switches it off.
    pub fn set_sent_camera(&self, closed: Option<Arc<AtomicBool>>) {
        *self.sent_camera.lock().expect("sent camera lock") = closed;
    }

    /// The effects run on a thread of their own and can hand in a picture after the camera went
    /// off, so the camera is asked here and not when the picture comes in.
    pub fn cutout(&self) -> Option<Arc<Cutout>> {
        let camera = self.sent_camera.lock().expect("sent camera lock");
        if camera
            .as_ref()
            .is_none_or(|closed| closed.load(Ordering::SeqCst))
        {
            return None;
        }
        self.cutout.lock().expect("cutout lock").clone()
    }

    /// Teams: "Portrait blur" in place of "Standard blur".
    pub fn set_light_blur(&self, light: bool) {
        self.light_blur.store(light, Ordering::Relaxed);
    }

    pub fn set_picture(&self, picture: Option<Arc<BackgroundPicture>>) {
        self.background.lock().expect("background lock").picture = picture;
    }

    fn picture(&self) -> Option<Arc<BackgroundPicture>> {
        self.background
            .lock()
            .expect("background lock")
            .picture
            .clone()
    }

    pub fn set_effects(&self, effects: CameraEffects) {
        *self.effects.lock().expect("effects lock") = effects;
    }

    pub fn effects(&self) -> CameraEffects {
        *self.effects.lock().expect("effects lock")
    }

    /// The screen to replace. As in Teams only a picture does that, blur does not.
    pub(crate) fn screen_color(&self) -> Option<ScreenColor> {
        let effects = self.effects();
        (effects.screen_color).filter(|_| {
            effects.green_screen && !self.presenter_mode().cuts_out() && self.picture().is_some()
        })
    }

    pub fn active(&self) -> bool {
        self.enabled() || self.presenter_mode().cuts_out() || self.effects().alters_frame()
    }

    pub fn average_ms(&self) -> f32 {
        self.average_micros.load(Ordering::Relaxed) as f32 / 1000.
    }

    pub fn set_model(&self, model: &'static str) {
        *self.model.lock().expect("model lock") = model;
    }

    pub fn model(&self) -> &'static str {
        *self.model.lock().expect("model lock")
    }

    pub fn set_composed_on_gpu(&self, on_gpu: bool) {
        self.composed_on_gpu.store(on_gpu, Ordering::Relaxed);
    }

    /// Whether the last background was composed by `gpu_effects`.
    pub fn composed_on_gpu(&self) -> bool {
        self.composed_on_gpu.load(Ordering::Relaxed)
    }

    pub(crate) fn note_steps(&self, mask: Duration, matte: Duration, background: Duration) {
        let mut steps = self.steps.lock().expect("steps lock");
        steps.frames += 1;
        steps.mask += mask;
        steps.matte += matte;
        steps.background += background;
    }

    pub(crate) fn note_gpu_steps(&self, mask: Duration, gpu_compose: Duration) {
        let mut steps = self.steps.lock().expect("steps lock");
        steps.frames += 1;
        steps.gpu_frames += 1;
        steps.mask += mask;
        steps.gpu_compose += gpu_compose;
    }

    pub fn push_compositor_event(&self, event: impl Into<String>) {
        let mut events = self
            .compositor_events
            .lock()
            .expect("compositor events lock");
        if events.len() >= MAX_COMPOSITOR_EVENTS {
            events.pop_front();
        }
        events.push_back(event.into());
    }

    pub fn drain_compositor_events(&self) -> Vec<String> {
        self.compositor_events
            .lock()
            .expect("compositor events lock")
            .drain(..)
            .collect()
    }

    pub(crate) fn set_inference(&self, inference: Duration) {
        self.inference_micros
            .store(inference.as_micros() as u64, Ordering::Relaxed);
    }

    /// The steps since the last call, for the stats line of the call report.
    pub(crate) fn take_steps_summary(&self) -> Option<String> {
        let steps = std::mem::take(&mut *self.steps.lock().expect("steps lock"));
        let inference = Duration::from_micros(self.inference_micros.load(Ordering::Relaxed));
        steps.summary(inference, self.composed_on_gpu())
    }

    pub fn set_average_ms(&self, average_ms: f64) {
        self.average_micros
            .store((average_ms * 1000.) as u32, Ordering::Relaxed);
    }

    /// The largest frame the mixer takes, in macroblocks; 0 for no limit.
    pub fn set_send_max_fs(&self, max_fs: u32) {
        self.send_max_fs.store(max_fs, Ordering::Relaxed);
    }

    pub fn send_max_fs(&self) -> u32 {
        self.send_max_fs.load(Ordering::Relaxed)
    }
}

/// Replaces the background of a frame; the mask comes from the shared `MaskSource`.
pub struct BlurStage {
    settings: Arc<BlurSettings>,
    covered: Option<CoveredPicture>,
}

struct CoveredPicture {
    picture: Arc<BackgroundPicture>,
    planes: PicturePlanes,
}

impl BlurStage {
    pub fn new(settings: Arc<BlurSettings>) -> Self {
        BlurStage {
            settings,
            covered: None,
        }
    }

    fn refresh_covered(&mut self, width: usize, height: usize) {
        let Some(picture) = self.settings.picture() else {
            self.covered = None;
            return;
        };
        let fresh = self.covered.as_ref().is_some_and(|covered| {
            Arc::ptr_eq(&covered.picture, &picture) && covered.planes.fits(width, height)
        });
        if !fresh {
            let planes = PicturePlanes::new(&picture.covering(width, height), width, height);
            self.covered = Some(CoveredPicture { picture, planes });
        }
    }

    /// The chosen picture covered to `width` x `height`; `None` blurs the background.
    fn picture_planes(&mut self, width: usize, height: usize) -> Option<&PicturePlanes> {
        self.refresh_covered(width, height);
        self.covered.as_ref().map(|covered| &covered.planes)
    }

    pub(crate) fn backdrop(&mut self, width: usize, height: usize) -> Backdrop<'_> {
        let light = self.settings.light_blur.load(Ordering::Relaxed);
        match self.picture_planes(width, height) {
            Some(picture) => Backdrop::Picture(picture),
            None if light => Backdrop::LightBlur,
            None => Backdrop::Blur,
        }
    }

    /// Use the same crop as the compositor, without sampling any camera pixels.
    pub(crate) fn background_only(&mut self, buffer: &mut I420Buffer) {
        let (width, height) = (buffer.width() as usize, buffer.height() as usize);
        let (y, u, v) = buffer.data_mut();
        if let Some(picture) = self.picture_planes(width, height) {
            y.copy_from_slice(&picture.planes[0]);
            u.copy_from_slice(&picture.planes[1]);
            v.copy_from_slice(&picture.planes[2]);
        } else {
            // Limited-range I420 black.
            y.fill(16);
            u.fill(128);
            v.fill(128);
        }
    }

    pub fn compose(&mut self, buffer: &mut I420Buffer, matte: &Matte) {
        let backdrop = self.backdrop(buffer.width() as usize, buffer.height() as usize);
        composite(buffer, matte, backdrop);
    }
}

pub trait MaskInference: Send + 'static {
    fn infer(&mut self, frame: I420Buffer) -> Result<Mask>;

    /// A model on the GPU takes no CPU from the frames, so it may segment every frame.
    fn accelerated(&self) -> bool {
        false
    }

    fn model(&self) -> &'static str {
        "custom"
    }
}

type Frame = I420Buffer;

#[derive(Default)]
struct Outbox {
    mask: Mask,
    crossfade_from: Option<(Mask, f32)>,
    reference: LumaGrid,
    source_frame: u64,
    version: u64,
}

struct WorkerShared {
    inbox: Latest<(u64, u64, Duration, Frame)>,
    outbox: Mutex<Outbox>,
    published: Condvar,
    stride: AtomicU64,
    inference_micros: AtomicU64,
    model: Mutex<&'static str>,
    failed: AtomicBool,
}

fn stride_for(inference: Duration) -> u64 {
    if inference > VERY_SLOW_INFERENCE {
        3
    } else if inference > SLOW_INFERENCE {
        2
    } else {
        1
    }
}

fn still_cells(before: &LumaGrid, now: &LumaGrid, width: usize, height: usize) -> Vec<bool> {
    if before.is_empty() || (before.width, before.height) != (now.width, now.height) {
        return vec![false; width * height];
    }
    let differences: Vec<f32> = before
        .values
        .iter()
        .zip(&now.values)
        .map(|(old, new)| new - old)
        .collect();
    let mut sorted = differences.clone();
    let mid = sorted.len() / 2;
    let (_, exposure, _) = sorted.select_nth_unstable_by(mid, f32::total_cmp);
    let exposure = *exposure;
    let (columns, rows) = (now.width, now.height);
    let mut moved = vec![false; columns * rows];
    for (index, difference) in differences.iter().enumerate() {
        if (difference - exposure).abs() <= STILL_LUMA {
            continue;
        }
        let (column, row) = (index % columns, index / columns);
        for near_row in row.saturating_sub(1)..=(row + 1).min(rows - 1) {
            for near_column in column.saturating_sub(1)..=(column + 1).min(columns - 1) {
                moved[near_row * columns + near_column] = true;
            }
        }
    }
    (0..width * height)
        .map(|index| {
            let column = (index % width) * columns / width;
            let row = (index / width) * rows / height;
            !moved[row * columns + column]
        })
        .collect()
}

fn follow_fraction(elapsed: Duration, time_constant: Duration) -> f32 {
    let elapsed_seconds = elapsed.as_secs_f32();
    if elapsed_seconds <= 0. {
        return 0.;
    }
    1. - (-elapsed_seconds / time_constant.as_secs_f32()).exp()
}

/// What the filter remembers per mask cell. A lost cell fades slowly only where the picture
/// is still and the person has been for a while, so background the model hits now and then drops at once.
#[derive(Default)]
struct CellHistory {
    established: Mask,
    lost_for: Vec<Duration>,
}

impl CellHistory {
    fn starting_at(mask: &Mask) -> CellHistory {
        CellHistory {
            established: mask.clone(),
            lost_for: vec![Duration::ZERO; mask.values.len()],
        }
    }
}

fn smooth_into(
    current: &mut Mask,
    fresh: &Mask,
    previous: &Mask,
    still: &[bool],
    elapsed: Duration,
    history: &mut CellHistory,
) {
    if (current.width, current.height, current.matte) != (fresh.width, fresh.height, fresh.matte) {
        current.clone_from(fresh);
        *history = CellHistory::starting_at(fresh);
        return;
    }
    let follow_step = follow_fraction(elapsed, FOLLOW_TIME_CONSTANT);
    let loss_step = follow_fraction(elapsed, LOSS_TIME_CONSTANT);
    let still_flip_step = follow_fraction(elapsed, STILL_FLIP_TIME_CONSTANT);
    let established_step = follow_fraction(elapsed, ESTABLISHED_TIME_CONSTANT);
    let same_size = (previous.width, previous.height) == (fresh.width, fresh.height);
    let cells = current
        .values
        .iter_mut()
        .zip(&fresh.values)
        .zip(&mut history.established.values)
        .zip(&mut history.lost_for);
    for (index, (((value, &new), established), lost_for)) in cells.enumerate() {
        let holds = *established > ESTABLISHED && *lost_for <= LOSS_HOLD_CAP && still[index];
        *lost_for = if new >= PERSON {
            Duration::ZERO
        } else {
            lost_for.saturating_add(elapsed)
        };
        let change = new - *value;
        let step = if change >= 0. {
            let flipped = same_size && (new - previous.values[index]).abs() > FLIP;
            if still[index] && flipped {
                still_flip_step
            } else {
                follow_step
            }
        } else if holds {
            loss_step
        } else {
            follow_step
        };
        *value += change * step;
        *established += (new - *established) * established_step;
    }
}

struct ModelCrossfade {
    outgoing: Mask,
    started_at: Duration,
    same_mode: bool,
}

enum CrossfadeOutput {
    Blended(Mask),
    Separate(Mask, f32),
}

impl ModelCrossfade {
    fn start(previous: &Mask, target: &Mask, started_at: Duration) -> Option<Self> {
        if previous.is_empty() {
            return None;
        }
        let same_mode = (previous.matte, previous.tight) == (target.matte, target.tight);
        let outgoing = if same_mode {
            let values = if (previous.width, previous.height) == (target.width, target.height) {
                previous.values.clone()
            } else {
                previous.resampled(target.width, target.height)
            };
            Mask {
                width: target.width,
                height: target.height,
                values,
                matte: target.matte,
                tight: target.tight,
            }
        } else {
            // Keep the outgoing mask's own size and `matte` semantics so the
            // compositor refines each path separately before blending alpha.
            previous.clone()
        };
        Some(ModelCrossfade {
            outgoing,
            started_at,
            same_mode,
        })
    }

    fn step(
        &mut self,
        incoming: &Mask,
        reference_before: &LumaGrid,
        reference_now: &LumaGrid,
        timestamp: Duration,
    ) -> (CrossfadeOutput, bool) {
        self.outgoing = propagate(&self.outgoing, reference_before, reference_now);
        let elapsed = timestamp.saturating_sub(self.started_at);
        let weight = (elapsed.as_secs_f32() / MODEL_CROSSFADE.as_secs_f32()).clamp(0., 1.);
        let finished = elapsed >= MODEL_CROSSFADE;
        if self.same_mode {
            let values = self
                .outgoing
                .values
                .iter()
                .zip(&incoming.values)
                .map(|(&old, &new)| old * (1. - weight) + new * weight)
                .collect();
            let blended = Mask {
                width: incoming.width,
                height: incoming.height,
                values,
                matte: incoming.matte,
                tight: incoming.tight,
            };
            (CrossfadeOutput::Blended(blended), finished)
        } else {
            (
                CrossfadeOutput::Separate(self.outgoing.clone(), weight),
                finished,
            )
        }
    }
}

fn run_worker(shared: &WorkerShared, inference: &mut dyn MaskInference) {
    let mut smoothed = Mask::default();
    let mut smoothed_reference = LumaGrid::default();
    let mut previous_fresh = Mask::default();
    let mut history = CellHistory::default();
    let mut last_timestamp: Option<Duration> = None;
    let mut crossfade: Option<ModelCrossfade> = None;
    let mut history_start = 0;
    while let Some((source_frame, resume_at, timestamp, frame)) = shared.inbox.take() {
        let reference = LumaGrid::of(&frame);
        let started = Instant::now();
        let result = inference.infer(frame);
        if result.is_err() || history_start != resume_at {
            history_start = resume_at;
            smoothed = Mask::default();
            smoothed_reference = LumaGrid::default();
            previous_fresh = Mask::default();
            history = CellHistory::default();
            last_timestamp = None;
            crossfade = None;
        }
        let Ok(mut fresh) = result else {
            // Publish the loss of the mask just like a new result. Keep trying,
            // but never propagate or smooth in a person from before the error.
            let mut outbox = shared.outbox.lock().expect("outbox lock");
            *outbox = Outbox {
                source_frame,
                version: outbox.version + 1,
                ..Outbox::default()
            };
            shared.published.notify_all();
            continue;
        };
        let inferred = started.elapsed();
        shared
            .inference_micros
            .store(inferred.as_micros() as u64, Ordering::Relaxed);
        let stride = if inference.accelerated() {
            1
        } else {
            stride_for(inferred)
        };
        shared.stride.store(stride, Ordering::Relaxed);
        *shared.model.lock().expect("model lock") = inference.model();
        let elapsed = last_timestamp.map_or(Duration::ZERO, |previous| {
            timestamp.saturating_sub(previous)
        });
        fresh.clean_shape();
        let model_switched = !smoothed.is_empty()
            && (smoothed.width, smoothed.height, smoothed.matte)
                != (fresh.width, fresh.height, fresh.matte);
        if model_switched {
            // Start the fade clock at this first incoming mask's timestamp so
            // time spent loading the fallback runner never cuts into the fade.
            crossfade = ModelCrossfade::start(&smoothed, &fresh, timestamp);
        }
        if let Some(flow) = estimate(&smoothed_reference, &reference, &smoothed) {
            smoothed = warp(&smoothed, &flow);
            history.established = warp(&history.established, &flow);
        }
        let still = still_cells(&smoothed_reference, &reference, fresh.width, fresh.height);
        smooth_into(
            &mut smoothed,
            &fresh,
            &previous_fresh,
            &still,
            elapsed,
            &mut history,
        );
        last_timestamp = Some(timestamp);
        let (published_mask, crossfade_from) = if let Some(active_crossfade) = crossfade.as_mut() {
            let (output, finished) =
                active_crossfade.step(&smoothed, &smoothed_reference, &reference, timestamp);
            if finished {
                crossfade = None;
            }
            match output {
                CrossfadeOutput::Blended(blended) => (blended, None),
                CrossfadeOutput::Separate(outgoing, weight) => {
                    (smoothed.clone(), Some((outgoing, weight)))
                }
            }
        } else {
            (smoothed.clone(), None)
        };
        previous_fresh = fresh;
        smoothed_reference.clone_from(&reference);
        let mut outbox = shared.outbox.lock().expect("outbox lock");
        outbox.mask = published_mask;
        outbox.crossfade_from = crossfade_from;
        outbox.reference = reference;
        outbox.source_frame = source_frame;
        outbox.version += 1;
        shared.published.notify_all();
    }
}

/// One segmentation mask for every effect: a worker thread segments the newest frame, the caller never waits on it.
pub struct MaskSource {
    shared: Arc<WorkerShared>,
    worker: Option<JoinHandle<()>>,
    mask: Mask,
    crossfade_from: Option<(Mask, f32)>,
    reference: LumaGrid,
    source_frame: u64,
    seen_version: u64,
    frames: u64,
    resume_at: u64,
    started: Instant,
    rest: Duration,
}

impl MaskSource {
    /// The models load on the worker; the mask stays empty until the first result.
    pub fn new() -> Result<Self> {
        Ok(Self::spawn(|shared| {
            let mut ladder = LadderSegmenter::new().ok()?;
            ladder.await_choice(|| shared.inbox.is_closed());
            Some(PreferredSegmenter::new(ladder))
        }))
    }

    pub fn with_inference(inference: impl MaskInference) -> Self {
        Self::spawn(move |_| Some(inference))
    }

    fn spawn<Inference: MaskInference>(
        create: impl FnOnce(&WorkerShared) -> Option<Inference> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(WorkerShared {
            inbox: Latest::default(),
            outbox: Mutex::default(),
            published: Condvar::new(),
            stride: AtomicU64::new(1),
            inference_micros: AtomicU64::new(0),
            model: Mutex::new(""),
            failed: AtomicBool::new(false),
        });
        let worker_shared = shared.clone();
        let worker = std::thread::Builder::new()
            .name("segmentation".to_owned())
            .spawn(move || match create(&worker_shared) {
                Some(mut inference) => run_worker(&worker_shared, &mut inference),
                None => worker_shared.failed.store(true, Ordering::Relaxed),
            })
            .expect("segmentation thread");
        MaskSource {
            shared,
            worker: Some(worker),
            mask: Mask::default(),
            crossfade_from: None,
            reference: LumaGrid::default(),
            source_frame: 0,
            seen_version: 0,
            frames: 0,
            resume_at: 0,
            started: Instant::now(),
            rest: Duration::ZERO,
        }
    }

    /// How long the caller works on a frame once it has the mask.
    pub fn note_rest(&mut self, rest: Duration) {
        self.rest = rest;
    }

    pub fn due(&self) -> bool {
        self.frames
            .is_multiple_of(self.shared.stride.load(Ordering::Relaxed))
            || self.mask.is_empty()
    }

    pub fn mask(&self) -> &Mask {
        &self.mask
    }

    /// Outgoing mask and blend weight (`0..=1`) during a cross-mode model switch.
    pub fn outgoing(&self) -> Option<(&Mask, f32)> {
        self.crossfade_from
            .as_ref()
            .map(|(mask, weight)| (mask, *weight))
    }

    fn keeps_up(&self) -> bool {
        self.seen_version > 0 && self.inference() + self.rest <= FRAME_BUDGET
    }

    /// Whether the mask was made from the frame of the last `refresh`.
    pub fn is_current(&self) -> bool {
        !self.mask.is_empty() && self.age() == 0
    }

    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Relaxed)
    }

    /// The model that made the newest mask, empty until the first one.
    pub fn model(&self) -> &'static str {
        *self.shared.model.lock().expect("model lock")
    }

    /// How long the model took for the newest mask.
    pub fn inference(&self) -> Duration {
        Duration::from_micros(self.shared.inference_micros.load(Ordering::Relaxed))
    }

    /// The luma grid of the frame the mask was made from.
    pub fn reference(&self) -> &LumaGrid {
        &self.reference
    }

    /// Frames shown since the frame the current mask was made from.
    pub fn age(&self) -> u64 {
        self.frames.saturating_sub(self.source_frame + 1)
    }

    /// Keep the model warm but discard the mask and any in-flight result
    /// from before the pause. The person may have moved in the meantime.
    pub(crate) fn pause(&mut self) {
        self.resume_at = self.frames;
        self.mask = Mask::default();
        self.crossfade_from = None;
        self.reference = LumaGrid::default();
    }

    /// Call once per frame with a monotonic frame `timestamp`; `frame` is only
    /// read when `due`. A newer result can also be an empty mask if inference failed.
    pub fn refresh_at(&mut self, timestamp: Duration, frame: impl FnOnce() -> Frame) -> bool {
        let frame_index = self.frames;
        let due = self.due();
        if due {
            self.shared
                .inbox
                .put((frame_index, self.resume_at, timestamp, frame()));
        }
        self.frames += 1;
        let mut outbox = self.shared.outbox.lock().expect("outbox lock");
        if due && self.keeps_up() {
            (outbox, _) = self
                .shared
                .published
                .wait_timeout_while(outbox, MASK_WAIT, |outbox| {
                    outbox.version == self.seen_version || outbox.source_frame < frame_index
                })
                .expect("outbox lock");
        }
        if outbox.version == self.seen_version || outbox.source_frame < self.resume_at {
            return false;
        }
        self.seen_version = outbox.version;
        self.mask.clone_from(&outbox.mask);
        self.crossfade_from.clone_from(&outbox.crossfade_from);
        self.reference.clone_from(&outbox.reference);
        self.source_frame = outbox.source_frame;
        true
    }

    /// Call once per frame; `frame` is only read when `due`. A newer result
    /// can also be an empty mask if inference failed.
    pub fn refresh(&mut self, frame: impl FnOnce() -> Frame) -> bool {
        self.refresh_at(self.started.elapsed(), frame)
    }
}

impl Drop for MaskSource {
    fn drop(&mut self) {
        self.shared.inbox.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::i420_from_rgba;

    const MASK_WIDTH: usize = 256;
    const MASK_HEIGHT: usize = 144;
    const WIDTH: usize = 160;
    const HEIGHT: usize = 90;

    #[test]
    fn only_the_current_picture_load_can_uncover_the_camera_or_report_an_error() {
        let settings = Arc::new(BlurSettings::default());
        let picture = || BackgroundPicture::from_rgb(vec![255; 12], 2, 2).unwrap();
        let failure = || crate::error::Error::Webrtc("unreadable image".into());
        let first = settings.begin_picture_load();
        let second = settings.begin_picture_load();
        let current = settings.begin_picture_load();
        first.finish(Ok(picture())).unwrap();
        second.finish(Err(failure())).unwrap();
        assert!(settings.background() == BackgroundMode::Pending);
        assert!(settings.picture().is_none());
        current.finish(Ok(picture())).unwrap();
        assert!(settings.background() == BackgroundMode::Enabled);
        assert!(settings.picture().is_some());

        let failed = settings.begin_picture_load();
        assert!(failed.finish(Err(failure())).is_err());
        assert!(settings.background() == BackgroundMode::Pending);
        assert!(settings.picture().is_none());
        let cancelled = settings.begin_picture_load();
        settings.set_background(false, None);
        cancelled.finish(Ok(picture())).unwrap();
        assert!(!settings.enabled());
        assert!(settings.picture().is_none());
    }

    fn checkerboard() -> Vec<u8> {
        let mut rgba = vec![255u8; WIDTH * HEIGHT * CHANNELS];
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                let value = if (row / 3 + column / 3) % 2 == 0 {
                    20
                } else {
                    235
                };
                rgba[(row * WIDTH + column) * CHANNELS..][..3].fill(value);
            }
        }
        rgba
    }

    fn oval_mask() -> Mask {
        Mask::from_fn(MASK_WIDTH, MASK_HEIGHT, |x, y| {
            if ((x - 0.5) * (x - 0.5)) / 0.04 + ((y - 0.5) * (y - 0.5)) / 0.09 <= 1. {
                1.
            } else {
                0.
            }
        })
    }

    fn pixel(rgba: &[u8], x: usize, y: usize) -> u8 {
        rgba[(y * WIDTH + x) * CHANNELS]
    }

    fn roughness(rgba: &[u8], x: usize, y: usize) -> i32 {
        (0..8)
            .map(|step| {
                (i32::from(pixel(rgba, x + step + 1, y)) - i32::from(pixel(rgba, x + step, y)))
                    .abs()
            })
            .sum()
    }

    fn grid(value: f32) -> LumaGrid {
        LumaGrid {
            width: 16,
            height: 9,
            values: vec![value; 16 * 9],
        }
    }

    fn flicker_after(before: &LumaGrid, now: &LumaGrid) -> f32 {
        let mut smoothed = Mask::filled(32, 18, 1.);
        let mut previous = Mask::filled(32, 18, 1.);
        let mut history = CellHistory::starting_at(&smoothed);
        let (mut lowest, mut highest) = (1f32, 0f32);
        for round in 0..120 {
            let fresh = Mask::filled(32, 18, if round % 2 == 0 { 0. } else { 1. });
            let still = still_cells(before, now, 32, 18);
            smooth_into(
                &mut smoothed,
                &fresh,
                &previous,
                &still,
                Duration::from_millis(33),
                &mut history,
            );
            previous = fresh;
            if round >= 10 {
                lowest = lowest.min(smoothed.values[0]);
                highest = highest.max(smoothed.values[0]);
            }
        }
        highest - lowest
    }

    #[test]
    fn a_mask_that_flips_on_a_still_picture_stays_calm() {
        assert!(flicker_after(&grid(100.), &grid(101.)) < 0.15);
    }

    #[test]
    fn gaining_the_person_follows_quickly() {
        let mut now = grid(100.);
        now.values[..4].fill(160.);
        let still = still_cells(&grid(100.), &now, 32, 18);
        let mut smoothed = Mask::filled(32, 18, 0.);
        let mut history = CellHistory::starting_at(&smoothed);
        let fresh = Mask::filled(32, 18, 1.);
        smooth_into(
            &mut smoothed,
            &fresh,
            &Mask::filled(32, 18, 0.),
            &still,
            Duration::from_millis(33),
            &mut history,
        );
        assert!(smoothed.values[0] > 0.75);
    }

    #[test]
    fn losing_the_person_decays_in_time_independent_of_stride() {
        let picture = grid(100.);
        let still = still_cells(&picture, &picture, 32, 18);
        let fresh = Mask::filled(32, 18, 0.);
        let mut stride_one = Mask::filled(32, 18, 1.);
        let mut history_one = CellHistory::starting_at(&stride_one);
        for _ in 0..3 {
            smooth_into(
                &mut stride_one,
                &fresh,
                &fresh,
                &still,
                Duration::from_millis(33),
                &mut history_one,
            );
        }
        let mut stride_three = Mask::filled(32, 18, 1.);
        let mut history_three = CellHistory::starting_at(&stride_three);
        smooth_into(
            &mut stride_three,
            &fresh,
            &fresh,
            &still,
            Duration::from_millis(99),
            &mut history_three,
        );
        assert!((stride_one.values[0] - stride_three.values[0]).abs() < 1e-4);

        let mut repeated_mistake = Mask::filled(32, 18, 1.);
        let mut history_mistake = CellHistory::starting_at(&repeated_mistake);
        for _ in 0..2 {
            smooth_into(
                &mut repeated_mistake,
                &fresh,
                &fresh,
                &still,
                Duration::from_millis(33),
                &mut history_mistake,
            );
        }
        assert!(repeated_mistake.values[0] > 0.60);
    }

    #[test]
    fn sustained_departure_clears_after_the_hold_cap() {
        let picture = grid(100.);
        let still = still_cells(&picture, &picture, 32, 18);
        let fresh = Mask::filled(32, 18, 0.);
        let mut smoothed = Mask::filled(32, 18, 1.);
        let mut history = CellHistory::starting_at(&smoothed);
        for _ in 0..10 {
            smooth_into(
                &mut smoothed,
                &fresh,
                &fresh,
                &still,
                Duration::from_millis(100),
                &mut history,
            );
        }
        assert!(smoothed.values[0] < 0.01);
    }

    const FRAME: Duration = Duration::from_millis(33);

    fn smoothed_over(
        start: f32,
        still: bool,
        frames: usize,
        interval: Duration,
        model: impl Fn(usize) -> f32,
    ) -> Vec<f32> {
        let mut smoothed = Mask::filled(1, 1, start);
        let mut previous = smoothed.clone();
        let mut history = CellHistory::starting_at(&smoothed);
        (0..frames)
            .map(|frame| {
                let fresh = Mask::filled(1, 1, model(frame));
                smooth_into(
                    &mut smoothed,
                    &fresh,
                    &previous,
                    &[still],
                    interval,
                    &mut history,
                );
                previous = fresh;
                smoothed.values[0]
            })
            .collect()
    }

    #[test]
    fn background_the_model_hits_now_and_then_does_not_stay_half_visible() {
        for still in [false, true] {
            let shown = smoothed_over(0., still, 60, FRAME, |frame| f32::from(frame % 10 == 0));
            let leftover = shown.iter().skip(3).step_by(10);
            assert!(leftover.copied().all(|alpha| alpha < 0.05), "{shown:?}");
        }
    }

    #[test]
    fn a_body_part_lost_for_a_few_frames_stays_covered_on_a_still_picture() {
        let shown = smoothed_over(1., true, 60, FRAME, |frame| {
            f32::from(!(30..34).contains(&frame))
        });
        assert!(shown.iter().all(|&alpha| alpha > 0.5), "{shown:?}");
    }

    #[test]
    fn a_frame_does_not_wait_when_the_rest_of_the_effect_needs_the_time() {
        let mut source = MaskSource::with_inference(SlowSegmenter {
            delay: Duration::from_millis(5),
            seen: Arc::default(),
        });
        source.seen_version = 1;
        source
            .shared
            .inference_micros
            .store(15_000, Ordering::Relaxed);
        assert!(source.keeps_up());
        source.note_rest(Duration::from_millis(20));
        assert!(!source.keeps_up());
    }

    #[test]
    fn a_moving_picture_follows_the_model_at_once() {
        let shown = smoothed_over(1., false, 3, FRAME, |_| 0.);
        assert!(shown[1] < 0.05, "{shown:?}");
    }

    #[test]
    fn a_fast_model_puts_the_mask_on_the_frame_it_was_made_from() {
        let mut source = MaskSource::with_inference(SlowSegmenter {
            delay: Duration::from_millis(5),
            seen: Arc::default(),
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !source.refresh(|| marked_frame(1)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!((0..50).any(|_| {
            source.refresh(|| marked_frame(1));
            source.is_current()
        }));
    }

    #[test]
    fn one_bad_mask_on_a_slow_computer_does_not_cut_the_person_away() {
        let shown = smoothed_over(1., true, 10, Duration::from_millis(200), |frame| {
            f32::from(frame != 5)
        });
        assert!(shown.iter().all(|&alpha| alpha > 0.4), "{shown:?}");
    }

    #[test]
    fn a_place_the_person_left_clears_within_a_quarter_second() {
        for still in [false, true] {
            let shown = smoothed_over(1., still, 8, FRAME, |_| 0.);
            assert!(shown[7] < 0.02, "{shown:?}");
        }
    }

    #[test]
    fn an_exposure_shift_of_the_whole_picture_is_not_motion() {
        assert!(flicker_after(&grid(100.), &grid(130.)) < 0.15);
    }

    #[test]
    fn only_cells_near_a_luma_change_count_as_moving() {
        let before = grid(100.);
        let mut now = grid(100.);
        now.values[0] = 160.;
        let still = still_cells(&before, &now, 16, 9);
        assert!(!still[0] && !still[1] && !still[16]);
        assert!(still[3] && still[8 * 16 + 15]);
        assert!(
            still_cells(&LumaGrid::default(), &now, 16, 9)
                .iter()
                .all(|cell| !cell)
        );
    }

    #[test]
    fn the_person_stays_sharp_and_the_background_is_smoothed() {
        let original = checkerboard();
        let mut blurred = original.clone();
        compose(&mut blurred, WIDTH, HEIGHT, &oval_mask());
        let (center_x, center_y) = (WIDTH / 2, HEIGHT / 2);
        assert_eq!(
            pixel(&blurred, center_x, center_y),
            pixel(&original, center_x, center_y)
        );
        assert_eq!(
            roughness(&blurred, center_x - 4, center_y),
            roughness(&original, center_x - 4, center_y)
        );
        assert!(roughness(&blurred, 2, 2) * 4 < roughness(&original, 2, 2));
        assert!(
            roughness(&blurred, WIDTH - 12, HEIGHT - 3) * 4
                < roughness(&original, WIDTH - 12, HEIGHT - 3)
        );
    }

    fn checkerboard_i420() -> I420Buffer {
        let mut buffer = I420Buffer::new(WIDTH as u32, HEIGHT as u32);
        let (stride_y, stride_u, _) = buffer.strides();
        let (plane_y, plane_u, plane_v) = buffer.data_mut();
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                plane_y[row * stride_y as usize + column] = if (row / 3 + column / 3) % 2 == 0 {
                    20
                } else {
                    235
                };
            }
        }
        for row in 0..HEIGHT / 2 {
            for column in 0..WIDTH / 2 {
                plane_u[row * stride_u as usize + column] = if (row / 3 + column / 3) % 2 == 0 {
                    60
                } else {
                    200
                };
            }
        }
        plane_v.fill(128);
        buffer
    }

    fn luma_roughness(buffer: &mut I420Buffer, x: usize, y: usize) -> i32 {
        let stride = buffer.strides().0 as usize;
        let plane = buffer.data_mut().0;
        (0..8)
            .map(|step| {
                (i32::from(plane[y * stride + x + step + 1])
                    - i32::from(plane[y * stride + x + step]))
                .abs()
            })
            .sum()
    }

    #[test]
    fn the_planar_blur_keeps_the_person_and_smooths_luma_and_chroma_outside() {
        let mut original = checkerboard_i420();
        let mut blurred = checkerboard_i420();
        compose_i420(&mut blurred, &oval_mask());
        let (center_x, center_y) = (WIDTH / 2, HEIGHT / 2);
        assert_eq!(
            luma_roughness(&mut blurred, center_x - 4, center_y),
            luma_roughness(&mut original, center_x - 4, center_y)
        );
        assert!(luma_roughness(&mut blurred, 2, 2) * 4 < luma_roughness(&mut original, 2, 2));
        let chroma = |buffer: &mut I420Buffer, x: usize, y: usize| {
            let stride = buffer.strides().1 as usize;
            i32::from(buffer.data_mut().1[y * stride + x])
        };
        assert_eq!(
            chroma(&mut blurred, center_x / 2, center_y / 2),
            chroma(&mut original, center_x / 2, center_y / 2)
        );
        let spread = |buffer: &mut I420Buffer| {
            (2..10)
                .map(|x| (chroma(buffer, x + 1, 2) - chroma(buffer, x, 2)).abs())
                .sum::<i32>()
        };
        assert!(spread(&mut blurred) * 4 < spread(&mut original));
    }

    #[test]
    fn the_planar_blur_matches_the_rgba_blur_on_gray_frames() {
        let mut planar = checkerboard_i420();
        planar.data_mut().1.fill(128);
        compose_i420(&mut planar, &oval_mask());
        let mut rgba = checkerboard();
        compose(&mut rgba, WIDTH, HEIGHT, &oval_mask());
        let stride = planar.strides().0 as usize;
        let plane = planar.data().0;
        let worst = (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .map(|(x, y)| (i32::from(plane[y * stride + x]) - i32::from(pixel(&rgba, x, y))).abs())
            .max()
            .unwrap();
        assert!(worst <= 24, "worst luma difference {worst}");
    }

    #[test]
    fn a_full_person_mask_leaves_the_planes_untouched() {
        let mut untouched = checkerboard_i420();
        compose_i420(&mut untouched, &Mask::filled(MASK_WIDTH, MASK_HEIGHT, 1.));
        let reference = checkerboard_i420();
        assert_eq!(untouched.data(), reference.data());
    }

    #[test]
    fn the_edge_between_person_and_background_is_feathered() {
        let original = checkerboard();
        let mut blurred = original.clone();
        let mut mask = oval_mask();
        compose(&mut blurred, WIDTH, HEIGHT, &mask);
        let edge_row = HEIGHT / 2;
        let changed_steps = (0..WIDTH - 1)
            .filter(|&x| {
                pixel(&blurred, x, edge_row) != pixel(&original, x, edge_row)
                    && pixel(&blurred, x + 1, edge_row) == pixel(&original, x + 1, edge_row)
            })
            .count();
        assert!(
            changed_steps <= 2,
            "a hard seam shows as one switch per side"
        );
        mask.values.fill(1.);
        let mut untouched = original.clone();
        compose(&mut untouched, WIDTH, HEIGHT, &mask);
        assert_eq!(untouched, original);
    }

    #[test]
    fn an_empty_mask_blurs_the_whole_frame() {
        let original = checkerboard();
        let mut blurred = original.clone();
        compose(
            &mut blurred,
            WIDTH,
            HEIGHT,
            &Mask::filled(MASK_WIDTH, MASK_HEIGHT, 0.),
        );
        assert!(roughness(&blurred, 70, 40) * 4 < roughness(&original, 70, 40));
        assert!(blurred.chunks(CHANNELS).all(|pixel| pixel[3] == 255));
    }

    fn cover_of(color: [u8; 3]) -> PicturePlanes {
        PicturePlanes::new(
            &BackgroundPicture::from_rgb(color.repeat(4 * 4), 4, 4)
                .unwrap()
                .covering(WIDTH, HEIGHT),
            WIDTH,
            HEIGHT,
        )
    }

    fn refine_rgba(mask: &Mask, rgba: &[u8], width: usize, height: usize) -> Matte {
        crate::matte::refine_rgba(mask, rgba, width, height)
    }

    #[test]
    fn the_person_stays_and_the_picture_replaces_everything_else() {
        let original = checkerboard();
        let mut replaced = original.clone();
        compose_image(
            &mut replaced,
            WIDTH,
            HEIGHT,
            &refine_rgba(&oval_mask(), &original, WIDTH, HEIGHT),
            &cover_of([10, 120, 200]),
        );
        let (center_x, center_y) = (WIDTH / 2, HEIGHT / 2);
        assert_eq!(
            pixel(&replaced, center_x, center_y),
            pixel(&original, center_x, center_y)
        );
        for (x, y) in [(2, 2), (WIDTH - 3, HEIGHT - 3), (2, HEIGHT - 3)] {
            let shown = &replaced[(y * WIDTH + x) * CHANNELS..][..4];
            assert!(
                shown
                    .iter()
                    .zip([10, 120, 200, 255])
                    .all(|(&shown, wanted)| shown.abs_diff(wanted) <= 3),
                "{shown:?}"
            );
        }
    }

    #[test]
    fn the_picture_edge_is_feathered_like_the_blur_edge() {
        let original = checkerboard();
        let mut replaced = original.clone();
        compose_image(
            &mut replaced,
            WIDTH,
            HEIGHT,
            &refine_rgba(&oval_mask(), &original, WIDTH, HEIGHT),
            &cover_of([0, 0, 0]),
        );
        let edge_row = HEIGHT / 2;
        let switches = (0..WIDTH - 1)
            .filter(|&x| {
                pixel(&replaced, x, edge_row) != pixel(&original, x, edge_row)
                    && pixel(&replaced, x + 1, edge_row) == pixel(&original, x + 1, edge_row)
            })
            .count();
        assert!(switches <= 2);
        let mut everyone = original.clone();
        compose_image(
            &mut everyone,
            WIDTH,
            HEIGHT,
            &refine_rgba(
                &Mask::filled(MASK_WIDTH, MASK_HEIGHT, 1.),
                &original,
                WIDTH,
                HEIGHT,
            ),
            &cover_of([0, 0, 0]),
        );
        assert_eq!(everyone, original);
        let empty = refine_rgba(
            &Mask::filled(MASK_WIDTH, MASK_HEIGHT, 0.),
            &original,
            WIDTH,
            HEIGHT,
        );
        let mut nobody = original;
        compose_image(&mut nobody, WIDTH, HEIGHT, &empty, &cover_of([0, 0, 0]));
        assert!(
            nobody
                .chunks(CHANNELS)
                .all(|pixel| pixel[..3] == [0, 0, 0] && pixel[3] == 255)
        );
    }

    fn wait_for_mask(source: &mut MaskSource, frame: impl Fn() -> Frame) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if source.refresh(&frame) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn the_mask_source_segments_when_due_and_keeps_one_mask() {
        let mut source = MaskSource::new().expect("model loads");
        assert!(wait_for_mask(&mut source, || i420_from_rgba(
            &checkerboard(),
            WIDTH as u32,
            HEIGHT as u32
        )));
        assert!(!source.mask().is_empty());
        assert_eq!(
            source.mask().values.len(),
            source.mask().width * source.mask().height
        );
        assert!(!source.model().is_empty());
        source.shared.stride.store(3, Ordering::Relaxed);
        source.frames = 1;
        assert!(!source.due());
        assert!(!source.refresh(|| unreachable!("a skipped frame is not read")));
    }

    struct SlowSegmenter {
        delay: Duration,
        seen: Arc<Mutex<Vec<u8>>>,
    }

    impl MaskInference for SlowSegmenter {
        fn infer(&mut self, frame: I420Buffer) -> Result<Mask> {
            let marker = frame.data().0[0];
            self.seen.lock().unwrap().push(marker);
            std::thread::sleep(self.delay);
            Ok(Mask::filled(
                MASK_WIDTH,
                MASK_HEIGHT,
                f32::from(marker) / 255.,
            ))
        }
    }

    fn marked_frame(marker: u8) -> Frame {
        let mut buffer = I420Buffer::new(2, 2);
        buffer.data_mut().0.fill(marker);
        buffer
    }

    #[test]
    fn a_slow_segmenter_never_blocks_the_sender() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut source = MaskSource::with_inference(SlowSegmenter {
            delay: Duration::from_millis(300),
            seen,
        });
        let started = Instant::now();
        for _ in 0..30 {
            source.refresh(|| marked_frame(1));
        }
        assert!(started.elapsed() < Duration::from_millis(150));
    }

    #[test]
    fn the_mask_age_counts_the_frames_shown_since_its_source_frame() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut source = MaskSource::with_inference(SlowSegmenter {
            delay: Duration::from_millis(60),
            seen: seen.clone(),
        });
        assert!(!source.refresh(|| marked_frame(5)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while seen.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut shown = 1;
        while !source.refresh(|| marked_frame(6)) && Instant::now() < deadline {
            shown += 1;
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(shown >= 3, "the mask came back before the model was done");
        assert_eq!(source.age(), shown);
        assert_eq!(source.reference().values.len(), 4);
        assert!(!source.refresh(|| marked_frame(7)));
        assert_eq!(source.age(), shown + 1);
    }

    #[test]
    fn the_worker_hands_over_the_newest_frame_and_drops_stale_ones() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut source = MaskSource::with_inference(SlowSegmenter {
            delay: Duration::from_millis(100),
            seen: seen.clone(),
        });
        for marker in [10, 20, 30, 40] {
            source.refresh(|| marked_frame(marker));
            std::thread::sleep(Duration::from_millis(5));
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while seen.lock().unwrap().last() != Some(&40) && Instant::now() < deadline {
            source.refresh(|| marked_frame(40));
            std::thread::sleep(Duration::from_millis(10));
        }
        let processed = seen.lock().unwrap().clone();
        assert_eq!(processed.last(), Some(&40));
        assert!(
            !processed.contains(&20) || !processed.contains(&30),
            "stale frames pile up: {processed:?}"
        );
    }

    struct FlickeringSegmenter {
        frames: u32,
    }

    impl MaskInference for FlickeringSegmenter {
        fn infer(&mut self, _frame: I420Buffer) -> Result<Mask> {
            self.frames += 1;
            if self.frames <= 2 {
                Ok(Mask::filled(MASK_WIDTH, MASK_HEIGHT, 1.))
            } else {
                Err(crate::error::Error::Webrtc("no mask".into()))
            }
        }
    }

    #[test]
    fn a_failing_segmenter_publishes_an_empty_mask_instead_of_the_person_from_before() {
        let mut source = MaskSource::with_inference(FlickeringSegmenter { frames: 0 });
        let frame = || i420_from_rgba(&vec![128u8; 16 * 16 * 4], 16, 16);
        assert!(wait_for_mask(&mut source, &frame));
        assert!(!source.mask().is_empty());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !source.mask().is_empty() && Instant::now() < deadline {
            source.refresh(&frame);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            source.mask().is_empty(),
            "the person from before the error must not stay"
        );
    }

    #[test]
    fn model_crossfade_blends_smoothly_over_300ms_instead_of_jumping() {
        let outgoing = Mask::filled(320, 192, 1.).into_matte();
        let incoming = Mask::filled(256, 144, 0.);
        let reference = grid(120.);
        let started_at = Duration::from_millis(500);
        let mut crossfade = ModelCrossfade::start(&outgoing, &incoming, started_at)
            .expect("non-empty mask starts crossfade");
        let (first, finished_first) = crossfade.step(&incoming, &reference, &reference, started_at);
        assert!(!finished_first);
        match first {
            CrossfadeOutput::Separate(mask, weight) => {
                assert!(mask.matte);
                assert_eq!((mask.width, mask.height), (320, 192));
                assert_eq!(weight, 0.);
            }
            CrossfadeOutput::Blended(_) => panic!("expected separate path when matte differs"),
        }

        let (mid, finished_mid) = crossfade.step(
            &incoming,
            &reference,
            &reference,
            started_at + Duration::from_millis(150),
        );
        assert!(!finished_mid);
        match mid {
            CrossfadeOutput::Separate(mask, weight) => {
                assert!(mask.matte);
                assert!((weight - 0.5).abs() < 1e-4);
            }
            CrossfadeOutput::Blended(_) => panic!("expected separate path when matte differs"),
        }

        let (end, finished_end) = crossfade.step(
            &incoming,
            &reference,
            &reference,
            started_at + Duration::from_millis(300),
        );
        assert!(finished_end);
        match end {
            CrossfadeOutput::Separate(_, weight) => assert_eq!(weight, 1.),
            CrossfadeOutput::Blended(_) => panic!("expected separate path when matte differs"),
        }

        // Same-mode switches blend directly in mask space.
        let outgoing_same = Mask::filled(320, 192, 1.);
        let mut same = ModelCrossfade::start(&outgoing_same, &incoming, started_at)
            .expect("non-empty mask starts crossfade");
        let (same_mid, same_finished) = same.step(
            &incoming,
            &reference,
            &reference,
            started_at + Duration::from_millis(150),
        );
        assert!(!same_finished);
        match same_mid {
            CrossfadeOutput::Blended(mask) => {
                assert_eq!((mask.width, mask.height, mask.matte), (256, 144, false));
                assert!((mask.values[0] - 0.5).abs() < 1e-4);
            }
            CrossfadeOutput::Separate(_, _) => panic!("expected blended path for same matte mode"),
        }
    }

    #[test]
    fn compositor_event_queue_is_bounded_and_drains_in_order() {
        let settings = BlurSettings::default();
        for index in 0..70 {
            settings.push_compositor_event(format!("event-{index}"));
        }
        let drained = settings.drain_compositor_events();
        assert_eq!(drained.len(), 64);
        assert_eq!(drained.first().map(String::as_str), Some("event-6"));
        assert_eq!(drained.last().map(String::as_str), Some("event-69"));
        assert!(settings.drain_compositor_events().is_empty());
    }

    #[test]
    fn steps_summary_emits_compose_gpu_with_timing_and_compose_cpu() {
        let settings = BlurSettings::default();
        settings.set_inference(Duration::from_millis(4));

        settings.set_composed_on_gpu(true);
        settings.note_gpu_steps(Duration::from_millis(1), Duration::from_millis(3));
        let gpu_summary = settings
            .take_steps_summary()
            .expect("gpu steps produce summary");
        assert!(
            gpu_summary.contains("compose=gpu"),
            "missing compose=gpu: {gpu_summary}"
        );
        assert!(
            gpu_summary.contains("gpu=3.0ms"),
            "missing gpu timing: {gpu_summary}"
        );
        assert!(
            gpu_summary.contains("mask=1.0ms"),
            "missing mask timing: {gpu_summary}"
        );
        assert!(
            gpu_summary.contains("inference=4.0ms"),
            "missing inference timing: {gpu_summary}"
        );

        settings.set_composed_on_gpu(false);
        settings.note_steps(
            Duration::from_millis(1),
            Duration::from_millis(2),
            Duration::from_millis(5),
        );
        let cpu_summary = settings
            .take_steps_summary()
            .expect("cpu steps produce summary");
        assert!(
            cpu_summary.contains("compose=cpu"),
            "missing compose=cpu: {cpu_summary}"
        );
        assert!(
            cpu_summary.contains("matte=2.0ms"),
            "missing matte timing: {cpu_summary}"
        );
        assert!(
            cpu_summary.contains("background=5.0ms"),
            "missing background timing: {cpu_summary}"
        );
    }
}
