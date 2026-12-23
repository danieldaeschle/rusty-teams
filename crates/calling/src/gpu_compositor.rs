//! Platform-neutral GPU camera compositor seam and lifecycle controller.
//!
//! `EffectsStage` delegates GPU compositing decisions to [`GpuCompositorController`],
//! which talks to a backend-specific [`GpuCompositor`] opened by a [`GpuCompositorFactory`]
//! and observes time through an injectable [`CompositorClock`].

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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

const IN_FLIGHT_MAX_WAIT: Duration = Duration::from_secs(2);
const MAX_CONSECUTIVE_GPU_TIMEOUTS: u32 = 3;
const COOLDOWN_TIERS: [Duration; 3] = [
    Duration::from_secs(15),
    Duration::from_secs(30),
    Duration::from_secs(60),
];
const FAILED_PROBES_BEFORE_REBUILD: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenMode {
    Async,
    Sync,
}

#[derive(Default)]
enum ControllerState {
    #[default]
    Untried,
    Opening {
        handle: JoinHandle<Result<Box<dyn GpuCompositor>, GpuComposeError>>,
        probing: bool,
    },
    Active {
        gpu: Box<dyn GpuCompositor>,
        in_flight_since: Option<Instant>,
    },
    Cooldown {
        gpu: Option<Box<dyn GpuCompositor>>,
        in_flight_since: Option<Instant>,
        until: Instant,
    },
    ProbePending {
        gpu: Box<dyn GpuCompositor>,
        in_flight_since: Option<Instant>,
    },
    Disabled,
}

/// Platform-neutral lifecycle controller for the GPU camera compositor.
pub struct GpuCompositorController {
    factory: Option<Arc<dyn GpuCompositorFactory>>,
    clock: Arc<dyn CompositorClock>,
    open_mode: OpenMode,
    state: ControllerState,
    consecutive_timeouts: u32,
    failed_probes: u32,
    cooldown_tier: usize,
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
            state: ControllerState::Disabled,
            consecutive_timeouts: 0,
            failed_probes: 0,
            cooldown_tier: 0,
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
            failed_probes: 0,
            cooldown_tier: 0,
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
            failed_probes: 0,
            cooldown_tier: 0,
        }
    }

    /// Permanently disables GPU compositing for this controller instance.
    pub fn disable(&mut self) {
        self.state = ControllerState::Disabled;
    }

    /// Cancels an active Cooldown so the next frame probes the GPU immediately.
    /// Has no effect when permanently [`ControllerState::Disabled`].
    pub fn cancel_cooldown(&mut self) {
        if !matches!(self.state, ControllerState::Cooldown { .. }) {
            return;
        }
        let ControllerState::Cooldown {
            gpu,
            in_flight_since,
            ..
        } = std::mem::replace(&mut self.state, ControllerState::Untried)
        else {
            unreachable!("checked above");
        };
        self.cooldown_tier = 0;
        self.failed_probes = 0;
        self.consecutive_timeouts = 0;
        self.state = match gpu {
            Some(gpu) => ControllerState::ProbePending {
                gpu,
                in_flight_since,
            },
            None => ControllerState::Untried,
        };
    }

    /// Attempts to compose `buffer` on the GPU.
    /// Returns `true` if `buffer` was composed on the GPU, or `false` if untouched for CPU fallback.
    pub fn compose(
        &mut self,
        buffer: &mut I420Buffer,
        mask: &Mask,
        picture: Option<&PicturePlanes>,
    ) -> bool {
        let Some(factory) = self.factory.as_ref().cloned() else {
            return false;
        };
        if !factory.handles_layout(buffer) {
            return false;
        }
        if matches!(self.state, ControllerState::Disabled) {
            return false;
        }
        if matches!(self.state, ControllerState::Untried) {
            self.begin_open(factory.clone(), false);
        }
        if let ControllerState::Cooldown { until, .. } = &self.state {
            if self.clock.now() < *until {
                return false;
            }
            let ControllerState::Cooldown {
                gpu,
                in_flight_since,
                ..
            } = std::mem::replace(&mut self.state, ControllerState::Disabled)
            else {
                unreachable!("checked above");
            };
            match gpu {
                Some(gpu) => {
                    self.state = ControllerState::ProbePending {
                        gpu,
                        in_flight_since,
                    };
                }
                None => {
                    self.begin_open(factory, true);
                }
            }
        }
        self.poll_opening();
        match std::mem::replace(&mut self.state, ControllerState::Disabled) {
            ControllerState::Active {
                gpu,
                in_flight_since,
            } => self.compose_active(gpu, in_flight_since, buffer, mask, picture),
            ControllerState::ProbePending {
                gpu,
                in_flight_since,
            } => self.compose_probe(gpu, in_flight_since, buffer, mask, picture),
            other => {
                self.state = other;
                false
            }
        }
    }

    fn compose_active(
        &mut self,
        mut gpu: Box<dyn GpuCompositor>,
        mut in_flight_since: Option<Instant>,
        buffer: &mut I420Buffer,
        mask: &Mask,
        picture: Option<&PicturePlanes>,
    ) -> bool {
        if let Some(submitted_at) = in_flight_since {
            match gpu.poll_in_flight() {
                Ok(GpuPollStatus::Ready) => {
                    in_flight_since = None;
                }
                Ok(GpuPollStatus::Pending) => {
                    let now = self.clock.now();
                    if now.saturating_duration_since(submitted_at) > IN_FLIGHT_MAX_WAIT {
                        eprintln!(
                            "camera effects: GPU submission still in flight past {} s, cooling down on CPU",
                            IN_FLIGHT_MAX_WAIT.as_secs()
                        );
                        self.consecutive_timeouts = 0;
                        self.enter_cooldown(Some(gpu), Some(submitted_at), now);
                    } else {
                        self.state = ControllerState::Active {
                            gpu,
                            in_flight_since: Some(submitted_at),
                        };
                    }
                    return false;
                }
                Err(GpuComposeError::Disabled) => {
                    self.state = ControllerState::Disabled;
                    return false;
                }
                Err(error) => {
                    self.handle_device_fault(gpu, &error);
                    return false;
                }
            }
        }
        let submitted_at = self.clock.now();
        match gpu.compose(buffer, mask, picture) {
            Ok(()) => {
                self.consecutive_timeouts = 0;
                self.failed_probes = 0;
                self.cooldown_tier = 0;
                self.state = ControllerState::Active {
                    gpu,
                    in_flight_since: None,
                };
                true
            }
            Err(GpuComposeError::Layout | GpuComposeError::Busy) => {
                self.state = ControllerState::Active {
                    gpu,
                    in_flight_since,
                };
                false
            }
            Err(GpuComposeError::Timeout) => {
                self.consecutive_timeouts += 1;
                if self.consecutive_timeouts == 1 {
                    eprintln!(
                        "camera effects: GPU compositor timed out on a frame, using CPU temporarily"
                    );
                }
                if self.consecutive_timeouts >= MAX_CONSECUTIVE_GPU_TIMEOUTS {
                    eprintln!(
                        "camera effects: GPU compositor cooling down after {} consecutive timeouts",
                        self.consecutive_timeouts
                    );
                    self.consecutive_timeouts = 0;
                    let now = self.clock.now();
                    self.enter_cooldown(Some(gpu), Some(submitted_at), now);
                } else {
                    self.state = ControllerState::Active {
                        gpu,
                        in_flight_since: Some(submitted_at),
                    };
                }
                false
            }
            Err(GpuComposeError::Disabled) => {
                self.state = ControllerState::Disabled;
                false
            }
            Err(error) => {
                self.handle_device_fault(gpu, &error);
                false
            }
        }
    }

    fn compose_probe(
        &mut self,
        mut gpu: Box<dyn GpuCompositor>,
        mut in_flight_since: Option<Instant>,
        buffer: &mut I420Buffer,
        mask: &Mask,
        picture: Option<&PicturePlanes>,
    ) -> bool {
        if let Some(submitted_at) = in_flight_since {
            match gpu.poll_in_flight() {
                Ok(GpuPollStatus::Ready) => {
                    in_flight_since = None;
                }
                Ok(GpuPollStatus::Pending) => {
                    self.handle_failed_probe(gpu, Some(submitted_at));
                    return false;
                }
                Err(GpuComposeError::Disabled) => {
                    self.state = ControllerState::Disabled;
                    return false;
                }
                Err(error) => {
                    self.handle_device_fault(gpu, &error);
                    return false;
                }
            }
        }
        let submitted_at = self.clock.now();
        match gpu.compose(buffer, mask, picture) {
            Ok(()) => {
                eprintln!(
                    "camera effects: GPU compositor recovered on {}",
                    gpu.adapter_name()
                );
                self.consecutive_timeouts = 0;
                self.failed_probes = 0;
                self.cooldown_tier = 0;
                self.state = ControllerState::Active {
                    gpu,
                    in_flight_since: None,
                };
                true
            }
            Err(GpuComposeError::Layout | GpuComposeError::Busy) => {
                self.state = ControllerState::ProbePending {
                    gpu,
                    in_flight_since,
                };
                false
            }
            Err(GpuComposeError::Timeout) => {
                self.handle_failed_probe(gpu, Some(submitted_at));
                false
            }
            Err(GpuComposeError::Disabled) => {
                self.state = ControllerState::Disabled;
                false
            }
            Err(error) => {
                self.handle_device_fault(gpu, &error);
                false
            }
        }
    }

    fn handle_failed_probe(
        &mut self,
        gpu: Box<dyn GpuCompositor>,
        in_flight_since: Option<Instant>,
    ) {
        self.failed_probes += 1;
        let now = self.clock.now();
        if self.failed_probes >= FAILED_PROBES_BEFORE_REBUILD {
            eprintln!(
                "camera effects: GPU compositor failed {} cooldown probes, scheduling device rebuild",
                self.failed_probes
            );
            gpu.mark_failed();
            self.failed_probes = 0;
            self.enter_cooldown(None, None, now);
        } else {
            self.enter_cooldown(Some(gpu), in_flight_since, now);
        }
    }

    fn handle_device_fault(&mut self, gpu: Box<dyn GpuCompositor>, error: &GpuComposeError) {
        eprintln!("camera effects: GPU compositor device fault ({error}), scheduling rebuild");
        gpu.mark_failed();
        self.consecutive_timeouts = 0;
        self.failed_probes = 0;
        let now = self.clock.now();
        self.enter_cooldown(None, None, now);
    }

    fn enter_cooldown(
        &mut self,
        gpu: Option<Box<dyn GpuCompositor>>,
        in_flight_since: Option<Instant>,
        now: Instant,
    ) {
        let duration = COOLDOWN_TIERS[self.cooldown_tier.min(COOLDOWN_TIERS.len() - 1)];
        self.cooldown_tier = (self.cooldown_tier + 1).min(COOLDOWN_TIERS.len() - 1);
        self.state = ControllerState::Cooldown {
            gpu,
            in_flight_since,
            until: now + duration,
        };
    }

    fn begin_open(&mut self, factory: Arc<dyn GpuCompositorFactory>, probing: bool) {
        match self.open_mode {
            OpenMode::Sync => {
                self.finish_open(factory.open(), probing);
            }
            OpenMode::Async => {
                self.state = match std::thread::Builder::new()
                    .name("camera effects gpu".to_owned())
                    .spawn(move || factory.open())
                {
                    Ok(handle) => ControllerState::Opening { handle, probing },
                    Err(error) => {
                        eprintln!("camera effects: composing on the CPU, {error}");
                        ControllerState::Disabled
                    }
                };
            }
        }
    }

    fn poll_opening(&mut self) {
        if !matches!(
            &self.state,
            ControllerState::Opening { handle, .. } if handle.is_finished()
        ) {
            return;
        }
        let ControllerState::Opening { handle, probing } =
            std::mem::replace(&mut self.state, ControllerState::Disabled)
        else {
            unreachable!("checked above");
        };
        match handle.join() {
            Ok(result) => self.finish_open(result, probing),
            Err(_) => {
                eprintln!("camera effects: composing on the CPU, opening the GPU panicked");
                self.state = ControllerState::Disabled;
            }
        }
    }

    fn finish_open(
        &mut self,
        result: Result<Box<dyn GpuCompositor>, GpuComposeError>,
        probing: bool,
    ) {
        match result {
            Ok(gpu) => {
                eprintln!("{}", activation_message(gpu.open_info()));
                self.state = if probing {
                    ControllerState::ProbePending {
                        gpu,
                        in_flight_since: None,
                    }
                } else {
                    ControllerState::Active {
                        gpu,
                        in_flight_since: None,
                    }
                };
            }
            Err(GpuComposeError::Disabled) => {
                eprintln!("camera effects: composing on the CPU, GPU effects are off");
                self.state = ControllerState::Disabled;
            }
            Err(error) => {
                eprintln!("camera effects: composing on the CPU, {error}");
                let now = self.clock.now();
                self.enter_cooldown(None, None, now);
            }
        }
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
