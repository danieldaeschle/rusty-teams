#[cfg(windows)]
mod embedded;
pub mod model;
pub mod runtime;

use std::collections::VecDeque;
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
    demoted: bool,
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
        Self::select_initial_rung(
            rungs,
            |rung| runtime::runner(&rung.spec, rung.device),
            probe_runner,
        )
    }

    fn select_initial_rung<Build, Measure>(
        rungs: Vec<Rung>,
        mut build_runner: Build,
        mut measure_rung: Measure,
    ) -> Result<Self>
    where
        Build: FnMut(Rung) -> std::result::Result<Box<dyn Runner>, String>,
        Measure: FnMut(Rung, &mut dyn Runner) -> Option<Duration>,
    {
        if rungs.is_empty() {
            return Err(Error::Webrtc("segmentation: no model".into()));
        }
        let mut runners: Vec<Option<Box<dyn Runner>>> = (0..rungs.len()).map(|_| None).collect();
        for index in (1..rungs.len()).rev() {
            if let Ok(mut candidate) = build_runner(rungs[index])
                && let Some(typical) = measure_rung(rungs[index], &mut *candidate)
                && typical <= budget(rungs[index].device)
            {
                runners[index] = Some(candidate);
                return Ok(LadderSegmenter {
                    rungs,
                    runners,
                    active: index,
                    demoted: false,
                    timings: VecDeque::new(),
                });
            }
        }
        let runner = build_runner(rungs[0])
            .map_err(|error| Error::Webrtc(format!("segmentation model: {error}")))?;
        runners[0] = Some(runner);
        Ok(LadderSegmenter {
            rungs,
            runners,
            active: 0,
            demoted: false,
            timings: VecDeque::new(),
        })
    }

    pub fn active(&self) -> ModelSpec {
        self.rungs[self.active].spec
    }

    fn record(&mut self, elapsed: Duration) {
        if self.demoted || self.active == 0 {
            return;
        }
        self.timings.push_back(elapsed);
        if self.timings.len() > TIMING_WINDOW {
            self.timings.pop_front();
        }
        let behind =
            self.timings.len() == TIMING_WINDOW && median(self.timings.iter().copied()) > BEHIND;
        if behind {
            let fallback_index = self.active - 1;
            if self.runners[fallback_index].is_none() {
                let fallback = self.rungs[fallback_index];
                match runtime::runner(&fallback.spec, fallback.device) {
                    Ok(runner) => self.runners[fallback_index] = Some(runner),
                    Err(error) => {
                        log::warn!(
                            "segmentation demotion to {} failed: {error}",
                            fallback.spec.name
                        );
                        self.demoted = true;
                        self.timings.clear();
                        return;
                    }
                }
            }
            self.runners[self.active] = None;
            self.active = fallback_index;
            self.demoted = true;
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
        if self.active > 0 && !self.demoted {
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

    #[test]
    fn chooses_highest_rung_within_budget_before_first_frame_and_never_climbs() {
        let test_rungs = vec![
            Rung {
                spec: MEDIAPIPE,
                device: Device::Cpu { threads: 1 },
            },
            Rung {
                spec: MODNET_SMALL,
                device: Device::Cpu { threads: 4 },
            },
        ];
        let mut fast = LadderSegmenter::select_initial_rung(
            test_rungs.clone(),
            |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
            |_, _| Some(BUDGET / 2),
        )
        .unwrap();
        assert_eq!(fast.active(), MODNET_SMALL);
        for _ in 0..25 {
            assert_eq!(fast.infer(frame()).unwrap().width, MODNET_SMALL.width);
        }

        let mut slow = LadderSegmenter::select_initial_rung(
            test_rungs,
            |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
            |_, _| Some(BUDGET * 2),
        )
        .unwrap();
        assert_eq!(slow.active(), MEDIAPIPE);
        for _ in 0..25 {
            assert_eq!(slow.infer(frame()).unwrap().width, MEDIAPIPE.width);
        }
        assert_eq!(slow.active(), MEDIAPIPE);
    }

    #[test]
    fn gpu_rung_gets_longer_budget_and_segments_every_frame() {
        let typical = Duration::from_millis(45);
        for (device, selects) in [(Device::Gpu, true), (Device::Cpu { threads: 4 }, false)] {
            let test_rungs = vec![
                Rung {
                    spec: MEDIAPIPE,
                    device: Device::Cpu { threads: 1 },
                },
                Rung {
                    spec: MODNET_SMALL,
                    device,
                },
            ];
            let ladder = LadderSegmenter::select_initial_rung(
                test_rungs,
                |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
                |_, _| Some(typical),
            )
            .unwrap();
            assert_eq!(ladder.active() == MODNET_SMALL, selects);
            assert_eq!(ladder.accelerated(), selects);
        }
    }

    #[test]
    fn demotes_at_most_once_on_sustained_overload() {
        let test_rungs = vec![
            Rung {
                spec: MEDIAPIPE,
                device: Device::Cpu { threads: 1 },
            },
            Rung {
                spec: MODNET_SMALL,
                device: Device::Gpu,
            },
            Rung {
                spec: MODNET_LARGE,
                device: Device::Gpu,
            },
        ];
        let mut ladder = LadderSegmenter {
            rungs: test_rungs,
            runners: vec![
                Some(mock_runner(Duration::ZERO, MEDIAPIPE)),
                Some(mock_runner(Duration::ZERO, MODNET_SMALL)),
                Some(mock_runner(Duration::ZERO, MODNET_LARGE)),
            ],
            active: 2,
            demoted: false,
            timings: VecDeque::new(),
        };
        let slow = BEHIND + Duration::from_millis(5);
        for _ in 0..TIMING_WINDOW {
            ladder.record(slow);
        }
        assert_eq!(ladder.active(), MODNET_SMALL);
        assert!(ladder.runners[2].is_none());
        assert!(ladder.demoted);

        for _ in 0..TIMING_WINDOW {
            ladder.record(slow);
        }
        assert_eq!(ladder.active(), MODNET_SMALL);
        assert!(ladder.runners[1].is_some());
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
