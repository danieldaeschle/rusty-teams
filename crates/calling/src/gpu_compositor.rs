//! Platform-neutral GPU camera compositor seam and lifecycle controller.
//!
//! `EffectsStage` delegates GPU compositing decisions to [`GpuCompositorController`],
//! which talks to a backend-specific [`GpuCompositor`] opened by a [`GpuCompositorFactory`]
//! and observes time through an injectable [`CompositorClock`].

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use libwebrtc::video_frame::I420Buffer;

use crate::composite::PicturePlanes;
use crate::mask::Mask;

/// Errors produced when opening, polling, or running a GPU camera compositor.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GpuComposeError {
    #[error("GPU effects are off")]
    Disabled,
    #[error("no usable GPU: {0}")]
    NoAdapter(String),
    #[error("GPU device: {0}")]
    Device(String),
    #[error("GPU wait timed out")]
    Timeout,
    #[error("frame layout the GPU path does not handle")]
    Layout,
    #[error("GPU compositor is busy on another camera worker")]
    Busy,
}

/// Non-blocking status of a previously timed-out GPU submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuPollStatus {
    /// No GPU work is in flight, or the previous submission has finished.
    Ready,
    /// A previous GPU submission is still executing.
    Pending,
}

/// Metadata describing an opened GPU compositor instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuOpenInfo {
    pub adapter_name: String,
    pub reused: bool,
}

/// Platform-neutral GPU camera compositor backend.
pub trait GpuCompositor: Send + 'static {
    /// Metadata about the adapter and whether the shared GPU context was reused.
    fn open_info(&self) -> &GpuOpenInfo;

    /// Convenience accessor for the GPU adapter name.
    fn adapter_name(&self) -> &str {
        &self.open_info().adapter_name
    }

    /// Composes `mask` and optional `picture` (or blur) into `buffer` in place.
    fn compose(
        &mut self,
        buffer: &mut I420Buffer,
        mask: &Mask,
        picture: Option<&PicturePlanes>,
    ) -> Result<(), GpuComposeError>;

    /// Non-blocking check for whether an earlier timed-out submission has finished.
    fn poll_in_flight(&mut self) -> Result<GpuPollStatus, GpuComposeError>;

    /// Marks the underlying shared GPU context as failed so a future open rebuilds it.
    fn mark_failed(&self);
}

/// Opens a [`GpuCompositor`] instance and reports whether a frame layout is supported.
pub trait GpuCompositorFactory: Send + Sync + 'static {
    /// Fast pre-check before opening or submitting to the GPU.
    fn handles_layout(&self, _buffer: &I420Buffer) -> bool {
        true
    }

    /// Opens (or reuses) a GPU compositor backend.
    fn open(&self) -> Result<Box<dyn GpuCompositor>, GpuComposeError>;
}

/// Injectable monotonic clock for deterministic lifecycle and recovery testing.
pub trait CompositorClock: Send + Sync + 'static {
    fn now(&self) -> Instant;
}

/// Production clock backed by [`Instant::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl CompositorClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

const MAX_CONSECUTIVE_GPU_TIMEOUTS: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenMode {
    Async,
    Sync,
}

#[derive(Default)]
enum ControllerState {
    #[default]
    Untried,
    Opening(JoinHandle<Result<Box<dyn GpuCompositor>, GpuComposeError>>),
    Ready(Box<dyn GpuCompositor>),
    Off,
}

/// Platform-neutral lifecycle controller for the GPU camera compositor.
pub struct GpuCompositorController {
    factory: Option<Arc<dyn GpuCompositorFactory>>,
    clock: Arc<dyn CompositorClock>,
    open_mode: OpenMode,
    state: ControllerState,
    consecutive_timeouts: u32,
}

impl GpuCompositorController {
    /// Creates the default controller for the current platform.
    pub fn default_for_platform() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::with_async_factory(
                Arc::new(crate::gpu_effects::LinuxGpuCompositorFactory),
                Arc::new(SystemClock),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::disabled()
        }
    }

    /// Creates a controller permanently in CPU-only mode.
    pub fn disabled() -> Self {
        Self {
            factory: None,
            clock: Arc::new(SystemClock),
            open_mode: OpenMode::Sync,
            state: ControllerState::Off,
            consecutive_timeouts: 0,
        }
    }

    /// Creates a controller that opens the GPU compositor synchronously on first use.
    /// Intended for deterministic unit tests without background thread races.
    pub fn with_factory(
        factory: Arc<dyn GpuCompositorFactory>,
        clock: Arc<dyn CompositorClock>,
    ) -> Self {
        Self {
            factory: Some(factory),
            clock,
            open_mode: OpenMode::Sync,
            state: ControllerState::Untried,
            consecutive_timeouts: 0,
        }
    }

    /// Creates a controller that opens the GPU compositor on a background worker thread.
    pub fn with_async_factory(
        factory: Arc<dyn GpuCompositorFactory>,
        clock: Arc<dyn CompositorClock>,
    ) -> Self {
        Self {
            factory: Some(factory),
            clock,
            open_mode: OpenMode::Async,
            state: ControllerState::Untried,
            consecutive_timeouts: 0,
        }
    }

    /// Permanently disables GPU compositing for this controller instance.
    pub fn disable(&mut self) {
        self.state = ControllerState::Off;
    }

    /// Attempts to compose `buffer` on the GPU.
    /// Returns `true` if `buffer` was composed on the GPU, or `false` if untouched for CPU fallback.
    pub fn compose(
        &mut self,
        buffer: &mut I420Buffer,
        mask: &Mask,
        picture: Option<&PicturePlanes>,
    ) -> bool {
        let Some(factory) = self.factory.as_ref() else {
            return false;
        };
        if !factory.handles_layout(buffer) {
            return false;
        }
        if matches!(self.state, ControllerState::Untried) {
            self.begin_open(factory.clone());
        }
        self.poll_opening();
        let ControllerState::Ready(gpu) = &mut self.state else {
            return false;
        };
        let _ = &self.clock;
        match gpu.compose(buffer, mask, picture) {
            Ok(()) => {
                self.consecutive_timeouts = 0;
                true
            }
            Err(GpuComposeError::Layout | GpuComposeError::Busy) => false,
            Err(GpuComposeError::Timeout) => {
                self.consecutive_timeouts += 1;
                if self.consecutive_timeouts == 1 {
                    eprintln!(
                        "camera effects: GPU compositor timed out on a frame, using CPU temporarily"
                    );
                }
                if self.consecutive_timeouts >= MAX_CONSECUTIVE_GPU_TIMEOUTS {
                    eprintln!(
                        "camera effects: GPU compositor off after {} consecutive timeouts, back on the CPU",
                        self.consecutive_timeouts
                    );
                    gpu.mark_failed();
                    self.state = ControllerState::Off;
                }
                false
            }
            Err(error) => {
                eprintln!("camera effects: GPU compositor off, back on the CPU: {error}");
                self.state = ControllerState::Off;
                false
            }
        }
    }

    fn begin_open(&mut self, factory: Arc<dyn GpuCompositorFactory>) {
        match self.open_mode {
            OpenMode::Sync => {
                self.finish_open(factory.open());
            }
            OpenMode::Async => {
                self.state = match std::thread::Builder::new()
                    .name("camera effects gpu".to_owned())
                    .spawn(move || factory.open())
                {
                    Ok(opening) => ControllerState::Opening(opening),
                    Err(error) => {
                        eprintln!("camera effects: composing on the CPU, {error}");
                        ControllerState::Off
                    }
                };
            }
        }
    }

    fn poll_opening(&mut self) {
        if !matches!(&self.state, ControllerState::Opening(opening) if opening.is_finished()) {
            return;
        }
        let ControllerState::Opening(opening) =
            std::mem::replace(&mut self.state, ControllerState::Off)
        else {
            unreachable!("checked above");
        };
        match opening.join() {
            Ok(result) => self.finish_open(result),
            Err(_) => {
                eprintln!("camera effects: composing on the CPU, opening the GPU panicked");
                self.state = ControllerState::Off;
            }
        }
    }

    fn finish_open(&mut self, result: Result<Box<dyn GpuCompositor>, GpuComposeError>) {
        self.state = match result {
            Ok(gpu) => {
                eprintln!("{}", activation_message(gpu.open_info()));
                ControllerState::Ready(gpu)
            }
            Err(error) => {
                eprintln!("camera effects: composing on the CPU, {error}");
                ControllerState::Off
            }
        };
    }
}

fn activation_message(info: &GpuOpenInfo) -> String {
    if info.reused {
        format!(
            "camera effects: composing on {} (reused)",
            info.adapter_name
        )
    } else {
        format!("camera effects: composing on {}", info.adapter_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct StubCompositor {
        info: GpuOpenInfo,
        composed: Arc<AtomicUsize>,
    }

    impl GpuCompositor for StubCompositor {
        fn open_info(&self) -> &GpuOpenInfo {
            &self.info
        }

        fn compose(
            &mut self,
            buffer: &mut I420Buffer,
            _mask: &Mask,
            _picture: Option<&PicturePlanes>,
        ) -> Result<(), GpuComposeError> {
            self.composed.fetch_add(1, Ordering::SeqCst);
            buffer.data_mut().0.fill(210);
            Ok(())
        }

        fn poll_in_flight(&mut self) -> Result<GpuPollStatus, GpuComposeError> {
            Ok(GpuPollStatus::Ready)
        }

        fn mark_failed(&self) {}
    }

    struct StubFactory {
        allow_layout: bool,
        opens: Arc<AtomicUsize>,
        composed: Arc<AtomicUsize>,
    }

    impl GpuCompositorFactory for StubFactory {
        fn handles_layout(&self, _buffer: &I420Buffer) -> bool {
            self.allow_layout
        }

        fn open(&self) -> Result<Box<dyn GpuCompositor>, GpuComposeError> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(StubCompositor {
                info: GpuOpenInfo {
                    adapter_name: "Stub GPU".into(),
                    reused: false,
                },
                composed: self.composed.clone(),
            }))
        }
    }

    #[test]
    fn unsupported_layout_skips_opening_gpu() {
        let opens = Arc::new(AtomicUsize::new(0));
        let composed = Arc::new(AtomicUsize::new(0));
        let factory = Arc::new(StubFactory {
            allow_layout: false,
            opens: opens.clone(),
            composed: composed.clone(),
        });
        let mut controller = GpuCompositorController::with_factory(factory, Arc::new(SystemClock));
        let mut buffer = I420Buffer::new(64, 36);
        let mask = Mask::filled(16, 9, 1.);

        assert!(!controller.compose(&mut buffer, &mask, None));
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(composed.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn async_factory_opens_off_thread_and_composes_once_ready() {
        let opens = Arc::new(AtomicUsize::new(0));
        let composed = Arc::new(AtomicUsize::new(0));
        let factory = Arc::new(StubFactory {
            allow_layout: true,
            opens: opens.clone(),
            composed: composed.clone(),
        });
        let mut controller =
            GpuCompositorController::with_async_factory(factory, Arc::new(SystemClock));
        let mask = Mask::filled(16, 9, 1.);

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut buffer = I420Buffer::new(64, 36);
            if controller.compose(&mut buffer, &mask, None) {
                assert!(buffer.data().0.iter().all(|&y| y == 210));
                break;
            }
            assert!(Instant::now() < deadline, "async GPU open did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(composed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn activation_message_distinguishes_fresh_open_from_reused_context() {
        let fresh = GpuOpenInfo {
            adapter_name: "Intel Arc".into(),
            reused: false,
        };
        let reused = GpuOpenInfo {
            adapter_name: "Intel Arc".into(),
            reused: true,
        };
        assert_eq!(
            activation_message(&fresh),
            "camera effects: composing on Intel Arc"
        );
        assert_eq!(
            activation_message(&reused),
            "camera effects: composing on Intel Arc (reused)"
        );
    }
}
