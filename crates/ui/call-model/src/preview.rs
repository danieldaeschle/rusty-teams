use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use calling::background::BackgroundPicture;
use calling::blur::BlurSettings;
use calling::camera::{CameraBinding, CameraSelection};
use calling::content_camera::I420Buffer;
use calling::green_screen::{CameraColors, ScreenColor};
use calling::running_camera::RunningCamera;
use calling::video_frame::surface_from_i420;
use calling::video_pattern::{PatternKind, pattern_frame};
use calling::{
    BackgroundChoice, CallUpdate, CameraEffects, ContentCamera, VideoHub, VideoKey,
    open_content_camera,
};
use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::background::{BackgroundLibrary, BackgroundPick};
use super::pictures::CallPictures;

const PREVIEW_MAX_WIDTH: u32 = 640;
const FPS_WINDOW: Duration = Duration::from_millis(900);

#[derive(Debug, Default, PartialEq, Eq)]
enum BackgroundStatus {
    WaitingForDownload {
        missing: bool,
    },
    Loading,
    #[default]
    Applied,
    Failed(u64),
}

#[derive(Default)]
struct BackgroundRequest {
    id: u64,
    pick: BackgroundPick,
    status: BackgroundStatus,
    image: Option<std::path::PathBuf>,
}

/// The live call can stop the preview before queuing a camera command,
/// without keeping the preview or its capture alive after the window closes.
#[derive(Clone, Debug, Default)]
pub struct PreviewCapture(Weak<RefCell<Option<RunningCamera>>>);

impl PreviewCapture {
    pub fn release(&self) {
        if let Some(capture) = self.0.upgrade() {
            capture.take();
        }
    }
}

pub struct CameraPreview {
    hub: Arc<VideoHub>,
    pictures: CallPictures,
    blur: Arc<BlurSettings>,
    background_request: Arc<Mutex<BackgroundRequest>>,
    capture: Rc<RefCell<Option<RunningCamera>>>,
    binding: Arc<OnceLock<CameraBinding>>,
    frames: Arc<AtomicU64>,
    failure: Arc<Mutex<Option<String>>>,
    counted: (Instant, u64),
    fps: Option<f32>,
    last_tick: Instant,
    last_failure: Option<String>,
    last_background_failed: bool,
    /// The newest colours while the user picks one, see `set_picking`.
    colors: Arc<Mutex<Option<CameraColors>>>,
    picking: Arc<AtomicBool>,
    edges: Arc<AtomicBool>,
}

impl CameraPreview {
    pub fn new() -> (Self, UnboundedReceiver<CallUpdate>) {
        let (sender, receiver) = unbounded_channel();
        let now = Instant::now();
        let preview = CameraPreview {
            hub: VideoHub::new(sender),
            pictures: CallPictures::default(),
            blur: Arc::new(BlurSettings::default()),
            background_request: Arc::new(Mutex::new(BackgroundRequest::default())),
            capture: Rc::default(),
            binding: Arc::default(),
            frames: Arc::new(AtomicU64::new(0)),
            failure: Arc::new(Mutex::new(None)),
            counted: (now, 0),
            fps: None,
            last_tick: now,
            last_failure: None,
            last_background_failed: false,
            colors: Arc::default(),
            picking: Arc::default(),
            edges: Arc::default(),
        };
        (preview, receiver)
    }

    pub fn capture_handle(&self) -> PreviewCapture {
        PreviewCapture(Rc::downgrade(&self.capture))
    }

    pub fn capturing(&self) -> bool {
        self.capture.borrow().is_some()
    }

    /// The running camera for the call. `None` while it has shown no picture yet or failed: the
    /// call then opens the camera itself. The call also gets the effect settings, so this
    /// preview goes on with fresh ones.
    pub fn hand_over(&mut self) -> Option<RunningCamera> {
        if self.failure().is_some() || self.frames.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let mut camera = self.capture.take()?;
        camera.detach();
        let mut latest = self
            .background_request
            .lock()
            .expect("background request lock");
        // The new id keeps a picture that is still loading away from the call's settings, and a
        // preview that starts again applies its background from scratch.
        let id = latest.id + 1;
        let shown = std::mem::replace(
            &mut *latest,
            BackgroundRequest {
                id,
                ..Default::default()
            },
        );
        drop(latest);
        camera.background = shown
            .image
            .filter(|_| shown.status == BackgroundStatus::Applied);
        self.blur = Arc::default();
        Some(camera)
    }

    pub fn binding(&self) -> Option<CameraBinding> {
        if !self.capturing() || self.failure().is_some() || self.frames.load(Ordering::Relaxed) == 0
        {
            return None;
        }
        self.binding.get().cloned()
    }

    pub fn start(&mut self, choice: impl Into<CameraSelection>, quality: calling::VideoQuality) {
        self.forget_capture();
        let binding = self.binding.clone();
        let mut show = self.shown_pictures();
        let failure = self.failure.clone();
        let mirror = self.blur.clone();
        let (picking, colors) = (self.picking.clone(), self.colors.clone());
        let started = RunningCamera::open(
            choice,
            quality,
            self.blur.clone(),
            move |buffer| {
                let flipped = mirror.effects().mirror;
                if picking.load(Ordering::Relaxed) {
                    *colors.lock().expect("colors lock") = Some(CameraColors::of(&buffer));
                }
                show(buffer, flipped);
            },
            move |reason| *failure.lock().expect("preview failure lock") = Some(reason),
            move |check| {
                if let Some(device) = check.capture_key.and_then(CameraBinding::for_capture) {
                    let _ = binding.set(device);
                }
            },
        );
        self.started(started);
    }

    /// Shows what a share of this whiteboard or document sends.
    pub fn start_content(&mut self, content: &ContentCamera) {
        self.forget_capture();
        self.edges = Arc::default();
        let edges = self.edges.clone();
        let mut show = self.shown_pictures();
        let failure = self.failure.clone();
        let started = open_content_camera(
            content,
            move |picture, found| {
                edges.store(found, Ordering::Relaxed);
                show(picture, false);
            },
            move |reason| *failure.lock().expect("preview failure lock") = Some(reason),
        );
        self.started(started);
    }

    /// Whether the edges of the whiteboard or document are known.
    pub fn edges_found(&self) -> bool {
        self.edges.load(Ordering::Relaxed)
    }

    fn forget_capture(&mut self) {
        self.capture.take();
        self.binding = Arc::default();
        self.failure = Arc::default();
        self.frames = Arc::default();
        self.counted = (Instant::now(), 0);
        self.fps = None;
    }

    fn shown_pictures(&self) -> impl FnMut(I420Buffer, bool) + Send + 'static {
        let hub = self.hub.clone();
        let frames = Arc::downgrade(&self.frames);
        move |buffer, flipped| {
            let Some(surface) = surface_from_i420(buffer, PREVIEW_MAX_WIDTH, flipped) else {
                return;
            };
            hub.publish_surface_if(VideoKey::LocalCamera, surface, || {
                let Some(current) = frames.upgrade() else {
                    return false;
                };
                current.fetch_add(1, Ordering::Relaxed);
                true
            });
        }
    }

    fn started(&self, camera: calling::Result<RunningCamera>) {
        match camera {
            Ok(capture) => *self.capture.borrow_mut() = Some(capture),
            Err(error) => {
                *self.failure.lock().expect("preview failure lock") = Some(error.to_string())
            }
        }
    }

    /// Keeps the colours of each picture for `color_at`. The caller shows the camera without a
    /// background meanwhile.
    pub fn set_picking(&self, picking: bool) {
        self.picking.store(picking, Ordering::Relaxed);
        self.colors.lock().expect("colors lock").take();
    }

    /// The colour at a place (0..1) of the shown picture, which covers an area of `aspect`.
    pub fn color_at(&self, place: (f32, f32), aspect: f32) -> Option<ScreenColor> {
        let colors = self.colors.lock().expect("colors lock");
        let mirrored = self.blur.effects().mirror;
        (colors.as_ref()).map(|colors| colors.at(place, aspect, mirrored))
    }

    pub fn publish_demo_frame(&self, tick: u32) {
        if let Some(surface) = surface_from_i420(
            pattern_frame(PatternKind::Camera, tick),
            PREVIEW_MAX_WIDTH,
            false,
        ) {
            self.hub.publish_surface(VideoKey::LocalCamera, surface);
        }
    }

    pub fn sync_background(&mut self, library: &BackgroundLibrary, pick: &BackgroundPick) -> bool {
        let mut latest = self
            .background_request
            .lock()
            .expect("background request lock");
        let selection = library.selection_revision;
        if &latest.pick == pick {
            match latest.status {
                BackgroundStatus::Applied | BackgroundStatus::Loading => return false,
                BackgroundStatus::Failed(revision) if revision == selection => return false,
                _ => {}
            }
        }
        let choice = library
            .choice_for(pick)
            .unwrap_or(BackgroundChoice::Pending);
        let waiting = BackgroundStatus::WaitingForDownload {
            missing: library.selection_missing(),
        };
        if choice == BackgroundChoice::Pending && &latest.pick == pick && latest.status == waiting {
            return false;
        }
        latest.id += 1;
        latest.pick = pick.clone();
        latest.image = match &choice {
            BackgroundChoice::Image(path) => Some(path.clone()),
            _ => None,
        };
        latest.status = match choice {
            BackgroundChoice::None | BackgroundChoice::Blur | BackgroundChoice::PortraitBlur => {
                self.blur
                    .set_light_blur(choice == BackgroundChoice::PortraitBlur);
                self.blur.set_picture(None);
                self.blur.set_enabled(choice != BackgroundChoice::None);
                BackgroundStatus::Applied
            }
            BackgroundChoice::Pending => {
                self.blur.wait_for_background();
                waiting
            }
            BackgroundChoice::Image(path) => {
                self.blur.wait_for_background();
                let request = latest.id;
                let blur = self.blur.clone();
                let latest_request = self.background_request.clone();
                std::thread::spawn(move || {
                    let picture = BackgroundPicture::load(&path);
                    let mut latest = latest_request.lock().expect("background request lock");
                    if latest.id != request {
                        return;
                    }
                    if let Ok(picture) = picture {
                        blur.set_picture(Some(Arc::new(picture)));
                        blur.set_enabled(true);
                        latest.status = BackgroundStatus::Applied;
                    } else {
                        latest.status = BackgroundStatus::Failed(selection);
                    }
                });
                BackgroundStatus::Loading
            }
        };
        true
    }

    pub fn background_failed(&self) -> bool {
        let latest = self
            .background_request
            .lock()
            .expect("background request lock");
        matches!(
            latest.status,
            BackgroundStatus::Failed(_) | BackgroundStatus::WaitingForDownload { missing: true }
        )
    }

    pub fn set_effects(&self, effects: CameraEffects) {
        self.blur.set_effects(effects);
    }

    pub fn take_frames(&mut self, cx: &mut App) {
        self.pictures.apply(&self.hub, cx);
    }

    pub fn image(&self, now: Instant) -> Option<Arc<RenderImage>> {
        self.pictures.live(&VideoKey::LocalCamera, now)
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.lock().expect("preview failure lock").clone()
    }

    pub fn fps(&self) -> Option<f32> {
        self.fps
    }

    /// Updates the measured preview frame rate once [`FPS_WINDOW`] has elapsed and checks for
    /// stale frame expiry or asynchronous camera/background failures. Returns `true` only when
    /// something displayed by the preview UI changed, so callers can avoid idle redraws.
    pub fn tick(&mut self, now: Instant) -> bool {
        let previous_tick = std::mem::replace(&mut self.last_tick, now);
        let stale_changed = self.pictures.has_newly_stale(previous_tick, now);
        let failure = self.failure();
        let failure_changed = failure != self.last_failure;
        if failure_changed {
            self.last_failure = failure;
        }
        let background_failed = self.background_failed();
        let background_changed = background_failed != self.last_background_failed;
        if background_changed {
            self.last_background_failed = background_failed;
        }
        let capturing = self.capturing();
        let mut fps_changed = false;
        if capturing || self.fps.is_some() {
            let total = self.frames.load(Ordering::Relaxed);
            let (since, previous) = self.counted;
            let elapsed = now.saturating_duration_since(since);
            if elapsed >= FPS_WINDOW {
                let previous_shown = self.fps.map(|fps| format!("{fps:.0}"));
                self.fps =
                    capturing.then(|| frames_per_second(total.saturating_sub(previous), elapsed));
                self.counted = (now, total);
                fps_changed = self.fps.map(|fps| format!("{fps:.0}")) != previous_shown;
            }
        }
        fps_changed || stale_changed || failure_changed || background_changed
    }

    pub fn stop(&mut self, cx: &mut App) {
        // Drop registers the stopping thread before the next capture starts.
        // The new capture thread waits for it, not the UI thread.
        self.capture.take();
        self.frames = Arc::default();
        self.hub.forget(&VideoKey::LocalCamera);
        self.pictures.clear(cx);
        self.fps = None;
    }
}

pub fn frames_per_second(frames: u64, elapsed: Duration) -> f32 {
    if elapsed.is_zero() {
        return 0.;
    }
    frames as f32 / elapsed.as_secs_f32()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use calling::running_camera::FakeCamera;

    use super::{BackgroundStatus, CameraPreview, frames_per_second};
    use crate::background::{BackgroundLibrary, BackgroundPick};

    #[test]
    fn live_camera_handoff_stops_capture_before_returning() {
        let (preview, _updates) = CameraPreview::new();
        let handle = preview.capture_handle();
        let (stopped, signal) = std::sync::mpsc::channel();
        let (_device, camera) = FakeCamera::open(move || stopped.send(()).unwrap(), |_| {});
        *preview.capture.borrow_mut() = Some(camera);
        handle.release();
        assert_eq!(signal.try_recv(), Ok(()));
        assert!(!preview.capturing());
    }

    #[test]
    fn a_camera_that_showed_a_picture_moves_to_the_call_without_closing() {
        let (mut preview, _updates) = CameraPreview::new();
        let (closed, signal) = std::sync::mpsc::channel();
        let (_device, camera) = FakeCamera::open(move || closed.send(()).unwrap(), |_| {});
        *preview.capture.borrow_mut() = Some(camera);
        assert!(preview.hand_over().is_none(), "no picture yet");
        assert!(preview.capturing());

        preview.frames.store(1, super::Ordering::Relaxed);
        let camera = preview.hand_over().expect("running camera");
        assert!(!preview.capturing());
        preview.capture_handle().release();
        assert!(signal.try_recv().is_err(), "the call keeps it open");
        drop(camera);
        assert_eq!(signal.try_recv(), Ok(()));
    }

    #[test]
    fn a_failed_preview_camera_is_not_handed_over() {
        let (mut preview, _updates) = CameraPreview::new();
        let (_device, camera) = FakeCamera::open(|| {}, |_| {});
        *preview.capture.borrow_mut() = Some(camera);
        preview.frames.store(1, super::Ordering::Relaxed);
        *preview.failure.lock().unwrap() = Some("unplugged".into());
        assert!(preview.hand_over().is_none());
    }

    #[test]
    fn the_shown_background_goes_with_the_camera_and_a_new_preview_starts_covered_again() {
        let directory = tempfile::tempdir().unwrap();
        let library = BackgroundLibrary::new(directory.path().to_owned());
        let path = directory.path().join("office.png");
        image::RgbImage::new(2, 2).save(&path).unwrap();
        let pick = BackgroundPick::Custom(path.clone());
        let (mut preview, _updates) = CameraPreview::new();
        preview.sync_background(&library, &pick);
        wait_for_decode(&preview);
        let (_device, camera) = FakeCamera::open(|| {}, |_| {});
        *preview.capture.borrow_mut() = Some(camera);
        preview.frames.store(1, super::Ordering::Relaxed);
        let camera = preview.hand_over().expect("running camera");
        assert_eq!(camera.background, Some(path));
        assert!(!preview.blur.enabled());
        assert!(preview.sync_background(&library, &pick));
        assert!(preview.blur.enabled());
    }

    fn wait_for_decode(preview: &CameraPreview) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while preview.background_request.lock().unwrap().status == BackgroundStatus::Loading {
            assert!(Instant::now() < deadline, "preview decode never finished");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_saved_background_downloads_even_with_a_complete_thumbnail_catalog() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join("config.json"),
            r#"{"videoBackgroundImages":[{"id":"office","src":"office.png"}]}"#,
        )
        .unwrap();
        let mut library = BackgroundLibrary::new(directory.path().to_owned());
        let image = library.find("office").unwrap().clone();
        let thumbnail = library.cache.thumbnail_path(&image);
        std::fs::create_dir_all(thumbnail.parent().unwrap()).unwrap();
        std::fs::write(thumbnail, b"thumbnail").unwrap();
        assert!(!library.needs_refresh());

        let pick = BackgroundPick::from_meta("default:office");
        let (mut preview, _receiver) = CameraPreview::new();
        assert!(preview.sync_background(&library, &pick));
        assert!(preview.blur.enabled());
        assert_eq!(library.begin_download(&pick), Some(image.clone()));
        assert_eq!(library.begin_download(&pick), None, "already downloading");
        library.finish_download(&image.id);
        assert_eq!(library.begin_download(&pick), Some(image.clone()), "retry");
        let path = library.cache.image_path(&image);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbImage::new(2, 2).save(&path).unwrap();
        library.finish_download(&image.id);
        assert_eq!(library.begin_download(&pick), None);
        assert!(preview.sync_background(&library, &pick));
        wait_for_decode(&preview);
        assert_eq!(
            preview.background_request.lock().unwrap().status,
            BackgroundStatus::Applied
        );
    }

    #[test]
    fn a_failed_preview_background_stays_covered_and_retries_only_on_reselection() {
        let directory = tempfile::tempdir().unwrap();
        let mut library = BackgroundLibrary::new(directory.path().to_owned());
        let path = directory.path().join("office.png");
        std::fs::write(&path, b"not a picture").unwrap();
        let pick = BackgroundPick::Custom(path.clone());
        let (mut preview, _receiver) = CameraPreview::new();
        assert!(preview.sync_background(&library, &pick));
        wait_for_decode(&preview);
        assert!(preview.background_failed());
        assert!(preview.blur.enabled());

        image::RgbImage::new(2, 2).save(&path).unwrap();
        assert!(!preview.sync_background(&library, &pick));
        assert!(preview.background_failed());
        library.selection_revision += 1;
        assert!(preview.sync_background(&library, &pick));
        wait_for_decode(&preview);
        assert_eq!(
            preview.background_request.lock().unwrap().status,
            BackgroundStatus::Applied
        );
        assert!(!preview.background_failed());
        assert!(preview.blur.enabled());
        assert!(!preview.sync_background(&library, &pick));
    }

    #[test]
    fn a_missing_catalog_entry_reports_failure_until_a_retry_recovers_the_preview() {
        let directory = tempfile::tempdir().unwrap();
        let mut library = BackgroundLibrary::new(directory.path().to_owned());
        let pick = BackgroundPick::from_meta("default:office");
        let (mut preview, _receiver) = CameraPreview::new();
        assert!(preview.sync_background(&library, &pick));
        assert!(!preview.background_failed());
        assert!(library.begin_refresh(&pick));
        library.finish_refresh(&pick, None);
        assert!(preview.sync_background(&library, &pick));
        assert!(preview.background_failed());
        assert!(preview.blur.enabled());
        assert!(!preview.sync_background(&library, &pick));

        let catalog = calling::background::parse_catalog(&serde_json::json!({
            "videoBackgroundImages": [{"id": "office", "src": "office.png"}]
        }));
        assert!(library.begin_refresh(&pick));
        library.finish_refresh(&pick, Some(catalog));
        assert!(preview.sync_background(&library, &pick));
        assert!(!preview.background_failed());
        assert!(preview.blur.enabled());

        let image = library.begin_download(&pick).unwrap();
        assert!(library.begin_refresh(&pick));
        library.finish_refresh(&pick, Some(vec![]));
        let path = library.cache.image_path(&image);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbImage::new(2, 2).save(path).unwrap();
        library.finish_download(&image.id);
        assert!(preview.sync_background(&library, &pick));
        wait_for_decode(&preview);
        assert_eq!(
            preview.background_request.lock().unwrap().status,
            BackgroundStatus::Applied
        );
    }

    #[test]
    fn a_missing_preview_background_keeps_the_camera_covered_until_none_is_chosen() {
        let directory = tempfile::tempdir().unwrap();
        let mut library = BackgroundLibrary::new(directory.path().to_owned());
        let (mut preview, _receiver) = CameraPreview::new();
        let pick = BackgroundPick::Default("office".into());
        assert!(library.begin_refresh(&pick));
        library.finish_refresh(&pick, None);
        assert!(preview.sync_background(&library, &pick));
        assert!(preview.background_failed());
        assert!(preview.blur.enabled());
        assert!(!preview.sync_background(&library, &pick));
        library.selection_revision += 1;
        assert!(!library.selection_missing());
        assert!(preview.sync_background(&library, &BackgroundPick::None));
        assert!(!preview.background_failed());
        assert!(!preview.blur.enabled());
    }

    #[test]
    fn frames_per_second_divides_by_elapsed_time() {
        assert_eq!(frames_per_second(30, Duration::from_secs(1)), 30.);
        assert_eq!(frames_per_second(15, Duration::from_millis(500)), 30.);
        assert_eq!(frames_per_second(10, Duration::ZERO), 0.);
    }

    #[test]
    fn a_preview_without_a_camera_reports_no_frames() {
        let (mut preview, _receiver) = CameraPreview::new();
        assert_eq!(preview.fps(), None);
        assert!(preview.image(Instant::now()).is_none());
        let later = Instant::now() + Duration::from_secs(5);
        assert!(!preview.tick(later));
        // An asynchronous camera failure triggers exactly one tick redraw.
        *preview.failure.lock().unwrap() = Some("camera disconnected".into());
        assert!(preview.tick(later + Duration::from_millis(500)));
        assert!(!preview.tick(later + Duration::from_secs(1)));
    }
}
