use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use libwebrtc::video_frame::I420Buffer;

use crate::blur::BlurSettings;
use crate::camera::{CameraCaptureStats, CameraCheck, CameraSelection, start_camera};
use crate::capture::Capture;
use crate::error::Result;
use crate::video_quality::VideoQuality;

type Deliver = Box<dyn FnMut(I420Buffer) + Send>;
type Failed = Box<dyn FnOnce(String) + Send>;

#[derive(Default)]
struct Route {
    deliver: Option<Deliver>,
    failed: Option<Failed>,
    failure: Option<String>,
    check: Option<CameraCheck>,
    label: String,
}

/// An open camera with its effects, which can move from the join preview to the call without
/// closing. It has one owner at a time, and dropping it switches the camera off.
pub struct RunningCamera {
    capture: Capture,
    route: Arc<Mutex<Route>>,
    pub(crate) blur: Arc<BlurSettings>,
    pub(crate) stats: Arc<CameraCaptureStats>,
    pub(crate) quality: VideoQuality,
    /// The background picture `blur` already shows.
    pub background: Option<PathBuf>,
}

/// What the new owner learns about the camera it took over.
pub(crate) struct TakenCamera {
    pub capture: Capture,
    pub check: Option<CameraCheck>,
    pub label: String,
}

impl std::fmt::Debug for RunningCamera {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RunningCamera")
    }
}

impl PartialEq for RunningCamera {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.route, &other.route)
    }
}

impl RunningCamera {
    pub fn open(
        choice: impl Into<CameraSelection>,
        quality: VideoQuality,
        blur: Arc<BlurSettings>,
        deliver: impl FnMut(I420Buffer) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
        checked: impl FnOnce(CameraCheck) + Send + 'static,
    ) -> Result<Self> {
        let stats = CameraCaptureStats::new();
        let route = Self::route(deliver, failed);
        let (opened, frames, failing, checking) =
            (route.clone(), route.clone(), route.clone(), route.clone());
        let capture = start_camera(
            choice,
            quality,
            blur.clone(),
            stats.clone(),
            move |label| opened.lock().expect("camera route").label = label,
            move |buffer| push(&frames, buffer),
            move |reason| fail(&failing, reason),
            move |check| {
                checking.lock().expect("camera route").check = Some(check.clone());
                checked(check);
            },
        )?;
        Ok(RunningCamera {
            capture,
            route,
            blur,
            stats,
            quality,
            background: None,
        })
    }

    fn route(
        deliver: impl FnMut(I420Buffer) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Arc<Mutex<Route>> {
        Arc::new(Mutex::new(Route {
            deliver: Some(Box::new(deliver)),
            failed: Some(Box::new(failed)),
            ..Route::default()
        }))
    }

    /// Frames go nowhere until the next owner takes them.
    pub fn detach(&mut self) {
        let mut route = self.route.lock().expect("camera route");
        route.deliver = None;
        route.failed = None;
    }

    /// `None` when the camera failed meanwhile: it is closed, and the caller opens its own.
    pub(crate) fn take_over(
        self,
        deliver: impl FnMut(I420Buffer) + Send + 'static,
        failed: impl FnOnce(String) + Send + 'static,
    ) -> Option<TakenCamera> {
        let mut route = self.route.lock().expect("camera route");
        if route.failure.is_some() {
            return None;
        }
        route.deliver = Some(Box::new(deliver));
        route.failed = Some(Box::new(failed));
        let (check, label) = (route.check.clone(), route.label.clone());
        drop(route);
        Some(TakenCamera {
            capture: self.capture,
            check,
            label,
        })
    }

    pub(crate) fn into_capture(self) -> Capture {
        self.capture
    }

    pub(crate) fn failed(&self) -> bool {
        self.route.lock().expect("camera route").failure.is_some()
    }
}

fn push(route: &Mutex<Route>, buffer: I420Buffer) {
    if let Some(deliver) = &mut route.lock().expect("camera route").deliver {
        deliver(buffer);
    }
}

fn fail(route: &Mutex<Route>, reason: String) {
    let failed = {
        let mut route = route.lock().expect("camera route");
        route.failure = Some(reason.clone());
        route.failed.take()
    };
    if let Some(failed) = failed {
        failed(reason);
    }
}

/// A camera without a device: its thread calls `closed` when it is switched off.
#[cfg(any(test, feature = "test-support"))]
pub struct FakeCamera {
    route: Arc<Mutex<Route>>,
}

#[cfg(any(test, feature = "test-support"))]
impl FakeCamera {
    pub fn open(
        closed: impl FnOnce() + Send + Sync + 'static,
        deliver: impl FnMut(I420Buffer) + Send + 'static,
    ) -> (Self, RunningCamera) {
        let route = RunningCamera::route(deliver, |_| {});
        let capture = Capture::spawn_thread("fake-camera", |_| {})
            .expect("thread")
            .on_stop(closed);
        let camera = RunningCamera {
            capture,
            route: route.clone(),
            blur: Arc::default(),
            stats: CameraCaptureStats::new(),
            quality: VideoQuality::default(),
            background: None,
        };
        (FakeCamera { route }, camera)
    }

    pub fn push(&self) {
        push(&self.route, I420Buffer::new(16, 16));
    }

    pub fn fail(&self) {
        fail(&self.route, "unplugged".into());
    }
}
