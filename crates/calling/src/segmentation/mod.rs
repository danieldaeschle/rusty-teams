#[cfg(any(windows, target_os = "linux"))]
mod embedded;
pub mod model;
pub mod runtime;

use std::collections::VecDeque;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use libwebrtc::video_frame::I420Buffer;

use crate::blur::MaskInference;
use crate::error::{Error, Result};
use crate::mask::Mask;
use model::{MEDIAPIPE, MODNET_LARGE, MODNET_SMALL, ModelSpec};
use runtime::{Device, Runner};

const BUDGET: Duration = Duration::from_millis(35);
const GPU_BUDGET: Duration = Duration::from_millis(50);
const BEHIND: Duration = Duration::from_millis(70);
const PROBE_AFTER: u32 = 15;
const PROBE_RUNS: usize = 5;
const TIMING_WINDOW: usize = 20;
const MODNET_CPU_THREADS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rung {
    pub spec: ModelSpec,
    pub device: Device,
}

pub fn rungs(onnx_runtime: bool, gpu: bool, on_battery: bool) -> Vec<Rung> {
    let mut rungs = vec![Rung {
        spec: MEDIAPIPE,
        device: Device::Cpu { threads: 1 },
    }];
    if !onnx_runtime {
        return rungs;
    }
    if gpu {
        // DirectML iGPU runs MODNET_SMALL efficiently even on battery; only skip MODNET_LARGE on battery.
        rungs.push(Rung {
            spec: MODNET_SMALL,
            device: Device::Gpu,
        });
        if !on_battery {
            rungs.push(Rung {
                spec: MODNET_LARGE,
                device: Device::Gpu,
            });
        }
    } else if !on_battery {
        rungs.push(Rung {
            spec: MODNET_SMALL,
            device: Device::Cpu {
                threads: MODNET_CPU_THREADS,
            },
        });
    }
    rungs
}

fn budget(device: Device) -> Duration {
    match device {
        Device::Gpu => GPU_BUDGET,
        Device::Cpu { .. } => BUDGET,
    }
}

fn median(timings: impl Iterator<Item = Duration>) -> Duration {
    let mut sorted: Vec<Duration> = timings.collect();
    sorted.sort();
    sorted.get(sorted.len() / 2).copied().unwrap_or_default()
}

type Probe = JoinHandle<Option<(Box<dyn Runner>, Duration)>>;

fn probe(rung: Rung, input: Vec<f32>) -> Probe {
    std::thread::spawn(move || {
        let mut runner = runtime::runner(&rung.spec, rung.device).ok()?;
        runner.run(input.clone()).ok()?;
        let mut timings = Vec::with_capacity(PROBE_RUNS);
        for _ in 0..PROBE_RUNS {
            let started = Instant::now();
            runner.run(input.clone()).ok()?;
            timings.push(started.elapsed());
        }
        Some((runner, median(timings.into_iter())))
    })
}

pub struct FixedSegmenter {
    spec: ModelSpec,
    runner: Box<dyn Runner>,
}

impl FixedSegmenter {
    pub fn new(spec: ModelSpec, device: Device) -> Result<Self> {
        let runner = runtime::runner(&spec, device)
            .map_err(|error| Error::Webrtc(format!("segmentation model: {error}")))?;
        Ok(FixedSegmenter { spec, runner })
    }
}

impl MaskInference for FixedSegmenter {
    fn infer(&mut self, mut frame: I420Buffer) -> Result<Mask> {
        let output = self
            .runner
            .run(self.spec.input(&mut frame))
            .map_err(|error| Error::Webrtc(format!("segmentation: {error}")))?;
        self.spec.mask(&output).ok_or_else(|| {
            Error::Webrtc(format!("segmentation output has {} values", output.len()))
        })
    }
}

pub struct LadderSegmenter {
    rungs: Vec<Rung>,
    runners: Vec<Option<Box<dyn Runner>>>,
    active: usize,
    next_probe: usize,
    probe: Option<(usize, Probe)>,
    served: u32,
    timings: VecDeque<Duration>,
}

impl LadderSegmenter {
    pub fn new() -> Result<Self> {
        Self::with_rungs(rungs(
            runtime::environment().is_some(),
            runtime::gpu_available(),
            on_battery(),
        ))
    }

    pub fn with_rungs(rungs: Vec<Rung>) -> Result<Self> {
        let first = rungs
            .first()
            .ok_or_else(|| Error::Webrtc("segmentation: no model".into()))?;
        let runner = runtime::runner(&first.spec, first.device)
            .map_err(|error| Error::Webrtc(format!("segmentation model: {error}")))?;
        let mut runners: Vec<Option<Box<dyn Runner>>> = rungs.iter().map(|_| None).collect();
        runners[0] = Some(runner);
        Ok(LadderSegmenter {
            next_probe: 1,
            rungs,
            runners,
            active: 0,
            probe: None,
            served: 0,
            timings: VecDeque::new(),
        })
    }

    pub fn active(&self) -> ModelSpec {
        self.rungs[self.active].spec
    }

    fn adopt_probe(&mut self) {
        let Some((rung, handle)) = self.probe.take_if(|(_, handle)| handle.is_finished()) else {
            return;
        };
        match handle.join().ok().flatten() {
            Some((runner, typical)) if typical <= budget(self.rungs[rung].device) => {
                self.runners[rung] = Some(runner);
                self.active = rung;
                self.timings.clear();
                self.served = 0;
                self.next_probe = rung + 1;
            }
            _ => self.next_probe = self.rungs.len(),
        }
    }

    fn start_probe(&mut self, frame: &mut I420Buffer) {
        if self.probe.is_some() || self.served < PROBE_AFTER || self.next_probe >= self.rungs.len()
        {
            return;
        }
        let rung = self.rungs[self.next_probe];
        self.probe = Some((self.next_probe, probe(rung, rung.spec.input(frame))));
    }

    fn record(&mut self, elapsed: Duration) {
        self.timings.push_back(elapsed);
        if self.timings.len() > TIMING_WINDOW {
            self.timings.pop_front();
        }
        let behind =
            self.timings.len() == TIMING_WINDOW && median(self.timings.iter().copied()) > BEHIND;
        if behind && self.active > 0 {
            self.runners[self.active] = None;
            self.active -= 1;
            self.next_probe = self.rungs.len();
            self.timings.clear();
        }
    }
}

impl MaskInference for LadderSegmenter {
    fn accelerated(&self) -> bool {
        self.rungs[self.active].device == Device::Gpu
    }

    fn model(&self) -> &'static str {
        self.active().name
    }

    fn infer(&mut self, mut frame: I420Buffer) -> Result<Mask> {
        self.adopt_probe();
        self.start_probe(&mut frame);
        let spec = self.rungs[self.active].spec;
        let input = spec.input(&mut frame);
        let runner = self.runners[self.active]
            .as_mut()
            .ok_or_else(|| Error::Webrtc("segmentation: runner missing".into()))?;
        let started = Instant::now();
        let output = runner
            .run(input)
            .map_err(|error| Error::Webrtc(format!("segmentation: {error}")))?;
        let elapsed = started.elapsed();
        self.served += 1;
        if self.active > 0 {
            self.record(elapsed);
        }
        spec.mask(&output).ok_or_else(|| {
            Error::Webrtc(format!("segmentation output has {} values", output.len()))
        })
    }
}

#[cfg(windows)]
fn on_battery() -> bool {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.ACLineStatus == 0
}

#[cfg(target_os = "linux")]
fn on_battery() -> bool {
    on_battery_in(std::path::Path::new("/sys/class/power_supply"))
}

#[cfg(target_os = "linux")]
fn on_battery_in(supplies: &std::path::Path) -> bool {
    std::fs::read_dir(supplies)
        .into_iter()
        .flatten()
        .flatten()
        .any(|supply| {
            let read =
                |name: &str| std::fs::read_to_string(supply.path().join(name)).unwrap_or_default();
            // Wireless peripherals also report discharging batteries. Some laptop
            // batteries have no scope attribute, so only exclude explicit devices.
            read("type").trim() == "Battery"
                && read("scope").trim() != "Device"
                && read("status").trim() == "Discharging"
        })
}

#[cfg(target_os = "macos")]
fn on_battery() -> bool {
    macos_power::on_battery()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_power_source_is_battery(power_source: &str) -> bool {
    matches!(power_source, "Battery Power" | "UPS Power")
}

#[cfg(target_os = "macos")]
mod macos_power {
    use std::ffi::{CStr, c_char, c_void};

    const CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *const c_void;
        fn IOPSGetProvidingPowerSourceType(snapshot: *const c_void) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFStringGetCString(
            the_string: *const c_void,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;
    }

    struct CfGuard(*const c_void);

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    pub(super) fn on_battery() -> bool {
        let snapshot = unsafe { IOPSCopyPowerSourcesInfo() };
        if snapshot.is_null() {
            return false;
        }
        let _guard = CfGuard(snapshot);
        // Get-rule: IOPSGetProvidingPowerSourceType returns a borrowed CFStringRef.
        let power_source = unsafe { IOPSGetProvidingPowerSourceType(snapshot) };
        if power_source.is_null() {
            return false;
        }
        let mut buffer = [0 as c_char; 64];
        let copied = unsafe {
            CFStringGetCString(
                power_source,
                buffer.as_mut_ptr(),
                buffer.len() as isize,
                CF_STRING_ENCODING_UTF8,
            )
        };
        if copied == 0 {
            return false;
        }
        let Ok(source) = (unsafe { CStr::from_ptr(buffer.as_ptr()) }).to_str() else {
            return false;
        };
        super::macos_power_source_is_battery(source)
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn on_battery() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::i420_from_rgba;

    struct Fixed(Duration, usize);

    impl Runner for Fixed {
        fn run(&mut self, _input: Vec<f32>) -> std::result::Result<Vec<f32>, String> {
            std::thread::sleep(self.0);
            Ok(vec![0.5; self.1])
        }
    }

    fn ladder(times: [Duration; 2]) -> LadderSegmenter {
        let rungs = vec![
            Rung {
                spec: MEDIAPIPE,
                device: Device::Cpu { threads: 1 },
            },
            Rung {
                spec: MODNET_SMALL,
                device: Device::Cpu { threads: 1 },
            },
        ];
        let mut ladder = LadderSegmenter::with_rungs(rungs.clone()).expect("mediapipe loads");
        ladder.runners[0] = Some(Box::new(Fixed(
            times[0],
            MEDIAPIPE.width * MEDIAPIPE.height,
        )));
        ladder.runners[1] = Some(Box::new(Fixed(
            times[1],
            MODNET_SMALL.width * MODNET_SMALL.height,
        )));
        ladder
    }

    fn frame() -> I420Buffer {
        i420_from_rgba(&vec![128u8; 64 * 36 * 4], 64, 36)
    }

    #[test]
    fn the_ladder_starts_small_and_steps_down_when_the_big_model_falls_behind() {
        let mut ladder = ladder([Duration::ZERO, BEHIND + Duration::from_millis(5)]);
        assert_eq!(ladder.infer(frame()).unwrap().width, MEDIAPIPE.width);
        ladder.active = 1;
        ladder.next_probe = 2;
        assert_eq!(ladder.infer(frame()).unwrap().width, MODNET_SMALL.width);
        for _ in 1..TIMING_WINDOW {
            ladder.infer(frame()).unwrap();
        }
        assert_eq!(ladder.active(), MEDIAPIPE);
        assert!(ladder.runners[1].is_none());
    }

    fn finished_probe(ladder: &mut LadderSegmenter, typical: Duration) {
        ladder.runners[1] = None;
        let handle = std::thread::spawn(move || {
            Some((
                Box::new(Fixed(
                    Duration::ZERO,
                    MODNET_SMALL.width * MODNET_SMALL.height,
                )) as Box<dyn Runner>,
                typical,
            ))
        });
        while !handle.is_finished() {
            std::thread::yield_now();
        }
        ladder.probe = Some((1, handle));
    }

    #[test]
    fn a_probe_within_budget_takes_over_and_a_slow_one_ends_the_climb() {
        for (typical, climbs) in [(BUDGET / 2, true), (BUDGET * 2, false)] {
            let mut ladder = ladder([Duration::ZERO, Duration::ZERO]);
            finished_probe(&mut ladder, typical);
            let mask = ladder.infer(frame()).unwrap();
            assert_eq!(mask.width == MODNET_SMALL.width, climbs);
            assert_eq!(ladder.next_probe, 2);
        }
    }

    #[test]
    fn a_gpu_rung_gets_a_longer_budget_and_segments_every_frame() {
        let typical = Duration::from_millis(45);
        for (device, climbs) in [(Device::Gpu, true), (Device::Cpu { threads: 4 }, false)] {
            let mut ladder = ladder([Duration::ZERO, Duration::ZERO]);
            ladder.rungs[1].device = device;
            finished_probe(&mut ladder, typical);
            ladder.infer(frame()).unwrap();
            assert_eq!(ladder.active() == MODNET_SMALL, climbs);
            assert_eq!(ladder.accelerated(), climbs);
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_wireless_peripheral_does_not_put_the_camera_in_battery_mode() {
        let supplies = tempfile::tempdir().unwrap();
        let battery = |name: &str| {
            let path = supplies.path().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("type"), "Battery\n").unwrap();
            std::fs::write(path.join("status"), "Discharging\n").unwrap();
            path
        };
        std::fs::write(battery("mouse").join("scope"), "Device\n").unwrap();
        assert!(!on_battery_in(supplies.path()));

        let laptop = battery("BAT0");
        assert!(on_battery_in(supplies.path()));
        std::fs::write(laptop.join("scope"), "System\n").unwrap();
        assert!(on_battery_in(supplies.path()));
        std::fs::write(laptop.join("status"), "Charging\n").unwrap();
        assert!(!on_battery_in(supplies.path()));
    }

    #[test]
    fn macos_power_source_detects_battery_and_ups() {
        assert!(macos_power_source_is_battery("Battery Power"));
        assert!(macos_power_source_is_battery("UPS Power"));
        assert!(!macos_power_source_is_battery("AC Power"));
        assert!(!macos_power_source_is_battery(""));
    }

    #[test]
    #[cfg(embedded_onnxruntime)]
    fn embedded_onnx_runtime_loads_and_offers_modnet() {
        let path = embedded::onnxruntime_path().expect("embedded onnxruntime extracts");
        assert!(path.is_file());
        assert!(
            ort::util::probe(&path).is_some_and(|version| version >= ort::MINOR_VERSION),
            "embedded library {} should satisfy API {}",
            path.display(),
            ort::MINOR_VERSION
        );
        assert!(runtime::environment().is_some());
        let available = rungs(true, runtime::gpu_available(), false);
        assert!(available.iter().any(|rung| rung.spec == MODNET_SMALL));
    }

    #[test]
    fn battery_missing_gpu_and_missing_onnx_runtime_shorten_the_ladder() {
        assert_eq!(
            rungs(true, true, true),
            vec![
                Rung {
                    spec: MEDIAPIPE,
                    device: Device::Cpu { threads: 1 },
                },
                Rung {
                    spec: MODNET_SMALL,
                    device: Device::Gpu,
                },
            ]
        );
        assert_eq!(rungs(true, false, true).len(), 1);
        assert_eq!(
            rungs(false, false, false).len(),
            1,
            "no matting model on tract"
        );
        assert_eq!(
            rungs(true, false, false)
                .iter()
                .map(|rung| rung.spec)
                .collect::<Vec<_>>(),
            vec![MEDIAPIPE, MODNET_SMALL]
        );
        assert_eq!(
            rungs(true, true, false).last().unwrap(),
            &Rung {
                spec: MODNET_LARGE,
                device: Device::Gpu
            }
        );
    }

    #[test]
    fn every_ladder_model_runs_and_answers_one_value_per_cell() {
        let onnx_specs = if runtime::environment().is_some() {
            vec![MEDIAPIPE, MODNET_SMALL]
        } else {
            Vec::new()
        };
        for spec in onnx_specs {
            let mut runner =
                runtime::runner(&spec, Device::Cpu { threads: 2 }).expect("model loads");
            let output = runner
                .run(spec.input(&mut frame()))
                .expect("inference runs");
            assert!(spec.mask(&output).is_some(), "{}", spec.name);
        }
        let mut tract = runtime::tract_only(&MEDIAPIPE);
        assert_eq!(
            tract.run(MEDIAPIPE.input(&mut frame())).unwrap().len(),
            MEDIAPIPE.width * MEDIAPIPE.height
        );
    }

    #[test]
    fn gpu_accelerator_runs_modnet_rungs_when_available() {
        if !runtime::gpu_available() {
            return;
        }
        let mut src = frame();
        for spec in [MEDIAPIPE, MODNET_SMALL, MODNET_LARGE] {
            let input = spec.input(&mut src);
            // Headless CI runners (e.g. Windows VMs with embedded DirectML DLL
            // but no GPU adapter) can report `gpu_available() == true` while
            // failing to initialize or run a hardware session; treat that as skip.
            let Ok(mut gpu) = runtime::runner(&spec, Device::Gpu) else {
                return;
            };
            let Ok(actual) = gpu.run(input.clone()) else {
                return;
            };
            let mut cpu =
                runtime::runner(&spec, Device::Cpu { threads: 2 }).expect("cpu model loads");
            let expected = cpu.run(input).expect("cpu inference");
            assert!(spec.mask(&actual).is_some(), "{}", spec.name);
            let mean_diff: f32 = actual
                .iter()
                .zip(expected.iter())
                .map(|(a, b)| (a - b).abs())
                .sum::<f32>()
                / actual.len() as f32;
            assert!(
                mean_diff < 0.02,
                "{}: gpu/npu mask diverged from cpu (mean_diff={mean_diff})",
                spec.name
            );
        }
    }
}
