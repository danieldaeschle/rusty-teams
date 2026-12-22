#[cfg(windows)]
mod embedded;
pub mod model;
pub mod runtime;

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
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
const PROBE_RUNS: usize = 5;
const SELECTION_WAIT: Duration = Duration::from_secs(1);
const SELECTION_STEP: Duration = Duration::from_millis(20);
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

fn probe_runner(rung: Rung, runner: &mut dyn Runner) -> Option<Duration> {
    let mut buffer = I420Buffer::new(64, 36);
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    plane_y.fill(128);
    plane_u.fill(128);
    plane_v.fill(128);
    let input = rung.spec.input(&mut buffer);
    runner.run(input.clone()).ok()?;
    let mut timings = Vec::with_capacity(PROBE_RUNS);
    for _ in 0..PROBE_RUNS {
        let started = Instant::now();
        runner.run(input.clone()).ok()?;
        timings.push(started.elapsed());
    }
    Some(median(timings.into_iter()))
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
    selection: Option<Receiver<Selected>>,
    timings: VecDeque<Duration>,
}

type Selected = (usize, Box<dyn Runner>);

impl LadderSegmenter {
    pub fn new() -> Result<Self> {
        Self::with_rungs(rungs(
            runtime::environment().is_some(),
            runtime::gpu_available(),
            on_battery(),
        ))
    }

    pub fn with_rungs(rungs: Vec<Rung>) -> Result<Self> {
        Self::select_rung(
            rungs,
            |rung| runtime::runner(&rung.spec, rung.device),
            probe_runner,
        )
    }

    /// Chooses the best rung within budget on its own thread. Until it is ready the
    /// smallest model serves, then `infer` changes to the chosen rung once.
    fn select_rung<Build, Measure>(
        rungs: Vec<Rung>,
        build_runner: Build,
        measure_rung: Measure,
    ) -> Result<Self>
    where
        Build: Fn(Rung) -> std::result::Result<Box<dyn Runner>, String> + Clone + Send + 'static,
        Measure: Fn(Rung, &mut dyn Runner) -> Option<Duration> + Send + 'static,
    {
        let first = *rungs
            .first()
            .ok_or_else(|| Error::Webrtc("segmentation: no model".into()))?;
        let selection = (rungs.len() > 1).then(|| {
            let (chosen, selection) = channel();
            let (candidates, build_candidate) = (rungs.clone(), build_runner.clone());
            std::thread::spawn(move || {
                for (index, &rung) in candidates.iter().enumerate().skip(1).rev() {
                    if let Ok(mut runner) = build_candidate(rung)
                        && measure_rung(rung, &mut *runner)
                            .is_some_and(|typical| typical <= budget(rung.device))
                    {
                        let _ = chosen.send((index, runner));
                        return;
                    }
                }
            });
            selection
        });
        let runner = build_runner(first)
            .map_err(|error| Error::Webrtc(format!("segmentation model: {error}")))?;
        let mut runners: Vec<Option<Box<dyn Runner>>> = rungs.iter().map(|_| None).collect();
        runners[0] = Some(runner);
        Ok(LadderSegmenter {
            rungs,
            runners,
            active: 0,
            selection,
            timings: VecDeque::new(),
        })
    }

    /// Gives the choice a moment, so most cameras start on their final model.
    pub(crate) fn await_choice(&mut self, stopped: impl Fn() -> bool) {
        let started = Instant::now();
        while self.selection.is_some() && started.elapsed() < SELECTION_WAIT && !stopped() {
            self.adopt_selection(SELECTION_STEP);
        }
    }

    fn adopt_selection(&mut self, wait: Duration) {
        let Some(selection) = &self.selection else {
            return;
        };
        match selection.recv_timeout(wait) {
            Ok((index, runner)) => {
                self.runners[index] = Some(runner);
                self.active = index;
                self.selection = None;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => self.selection = None,
        }
    }

    pub fn active(&self) -> ModelSpec {
        self.rungs[self.active].spec
    }

    fn record(&mut self, elapsed: Duration) {
        if self.active == 0 {
            return;
        }
        self.timings.push_back(elapsed);
        if self.timings.len() > TIMING_WINDOW {
            self.timings.pop_front();
        }
        let behind =
            self.timings.len() == TIMING_WINDOW && median(self.timings.iter().copied()) > BEHIND;
        if behind {
            self.step_down(|rung| runtime::runner(&rung.spec, rung.device));
        }
    }

    fn step_down(
        &mut self,
        build_runner: impl Fn(Rung) -> std::result::Result<Box<dyn Runner>, String>,
    ) {
        self.timings.clear();
        for index in (0..self.active).rev() {
            if self.runners[index].is_none() {
                let rung = self.rungs[index];
                match build_runner(rung) {
                    Ok(runner) => self.runners[index] = Some(runner),
                    Err(error) => {
                        log::warn!("segmentation: {} does not load: {error}", rung.spec.name);
                        continue;
                    }
                }
            }
            self.runners[self.active] = None;
            self.active = index;
            return;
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
        self.adopt_selection(Duration::ZERO);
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
        self.record(elapsed);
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

#[cfg(not(windows))]
fn on_battery() -> bool {
    on_battery_in(std::path::Path::new("/sys/class/power_supply"))
}

#[cfg(not(windows))]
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

    fn mock_runner(delay: Duration, spec: ModelSpec) -> Box<dyn Runner> {
        Box::new(Fixed(delay, spec.width * spec.height))
    }

    fn frame() -> I420Buffer {
        i420_from_rgba(&vec![128u8; 64 * 36 * 4], 64, 36)
    }

    fn three_rungs() -> Vec<Rung> {
        rungs(true, true, false)
    }

    #[test]
    fn the_best_rung_within_budget_serves_the_first_frame() {
        let choose = |typical: Duration| {
            let mut ladder = LadderSegmenter::select_rung(
                three_rungs(),
                |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
                move |rung, _| {
                    Some(if rung.spec == MODNET_LARGE {
                        typical
                    } else {
                        GPU_BUDGET
                    })
                },
            )
            .unwrap();
            ladder.adopt_selection(Duration::from_secs(10));
            ladder
        };
        assert_eq!(choose(GPU_BUDGET).active(), MODNET_LARGE);
        let mut small = choose(GPU_BUDGET * 2);
        for _ in 0..25 {
            assert_eq!(small.infer(frame()).unwrap().width, MODNET_SMALL.width);
        }
        assert!(small.accelerated());
    }

    #[test]
    fn a_rung_over_budget_leaves_the_smallest_model() {
        let device = Device::Cpu { threads: 4 };
        let mut candidates = three_rungs();
        candidates.truncate(1);
        candidates.push(Rung {
            spec: MODNET_SMALL,
            device,
        });
        let mut ladder = LadderSegmenter::select_rung(
            candidates,
            |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
            |_, _| Some(GPU_BUDGET),
        )
        .unwrap();
        ladder.adopt_selection(Duration::from_secs(10));
        assert_eq!(ladder.infer(frame()).unwrap().width, MEDIAPIPE.width);
        assert!(ladder.selection.is_none());
    }

    #[test]
    fn a_slow_choice_does_not_hold_back_the_first_mask() {
        let (release, released) = channel::<()>();
        let released = std::sync::Mutex::new(released);
        let mut ladder = LadderSegmenter::select_rung(
            three_rungs(),
            |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
            move |_, _| {
                released.lock().unwrap().recv().ok()?;
                Some(Duration::ZERO)
            },
        )
        .unwrap();
        let started = Instant::now();
        ladder.await_choice(|| true);
        assert!(
            started.elapsed() < SELECTION_WAIT,
            "a closed camera waits for nothing"
        );
        assert_eq!(ladder.infer(frame()).unwrap().width, MEDIAPIPE.width);
        release.send(()).unwrap();
        ladder.adopt_selection(Duration::from_secs(10));
        assert_eq!(ladder.infer(frame()).unwrap().width, MODNET_LARGE.width);
        assert!(ladder.selection.is_none(), "it changes up only once");
    }

    #[test]
    fn sustained_overload_steps_down_until_a_model_keeps_up() {
        let mut ladder = LadderSegmenter {
            rungs: three_rungs(),
            runners: vec![
                Some(mock_runner(Duration::ZERO, MEDIAPIPE)),
                Some(mock_runner(Duration::ZERO, MODNET_SMALL)),
                Some(mock_runner(Duration::ZERO, MODNET_LARGE)),
            ],
            active: 2,
            selection: None,
            timings: VecDeque::new(),
        };
        let slow = BEHIND + Duration::from_millis(5);
        for expected in [MODNET_SMALL, MEDIAPIPE, MEDIAPIPE] {
            for _ in 0..TIMING_WINDOW {
                ladder.record(slow);
            }
            assert_eq!(ladder.active(), expected);
        }
        assert!(ladder.runners[1].is_none() && ladder.runners[2].is_none());
    }

    #[test]
    fn a_step_down_skips_a_model_that_does_not_load() {
        let mut ladder = LadderSegmenter {
            rungs: three_rungs(),
            runners: vec![
                Some(mock_runner(Duration::ZERO, MEDIAPIPE)),
                None,
                Some(mock_runner(Duration::ZERO, MODNET_LARGE)),
            ],
            active: 2,
            selection: None,
            timings: VecDeque::new(),
        };
        ladder.step_down(|_| Err("no memory".to_owned()));
        assert_eq!(ladder.active(), MEDIAPIPE);
    }

    #[test]
    #[cfg(not(windows))]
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
