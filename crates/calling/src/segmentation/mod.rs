#[cfg(any(windows, target_os = "linux"))]
mod embedded;
pub mod model;
pub mod runtime;
pub mod vision;

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use libwebrtc::video_frame::I420Buffer;

use crate::blur::MaskInference;
use crate::error::{Error, Result};
use crate::mask::Mask;
use model::{MEDIAPIPE, ModelSpec, PP_HUMANSEG};
use runtime::{Device, Runner};

const BUDGET: Duration = Duration::from_millis(35);
const GPU_BUDGET: Duration = Duration::from_millis(50);
const BEHIND: Duration = Duration::from_millis(70);
const PROBE_RUNS: usize = 5;
const SELECTION_WAIT: Duration = Duration::from_secs(1);
const SELECTION_STEP: Duration = Duration::from_millis(20);
const TIMING_WINDOW: usize = 20;
const PP_HUMANSEG_CPU_THREADS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rung {
    pub spec: ModelSpec,
    pub device: Device,
}

/// One model for every computer that can run it. MediaPipe covers the start of a call
/// and computers without ONNX Runtime or too slow for more.
pub fn rungs(onnx_runtime: bool, gpu: bool) -> Vec<Rung> {
    let mut rungs = vec![Rung {
        spec: MEDIAPIPE,
        device: Device::Cpu { threads: 1 },
    }];
    if onnx_runtime {
        rungs.push(Rung {
            spec: PP_HUMANSEG,
            device: if gpu {
                Device::Gpu
            } else {
                Device::Cpu {
                    threads: PP_HUMANSEG_CPU_THREADS,
                }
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
    rgba_scratch: Vec<u8>,
}

impl FixedSegmenter {
    pub fn new(spec: ModelSpec, device: Device) -> Result<Self> {
        let runner = runtime::runner(&spec, device)
            .map_err(|error| Error::Webrtc(format!("segmentation model: {error}")))?;
        Ok(FixedSegmenter {
            spec,
            runner,
            rgba_scratch: Vec::new(),
        })
    }
}

impl MaskInference for FixedSegmenter {
    fn infer(&mut self, mut frame: I420Buffer) -> Result<Mask> {
        let output = self
            .runner
            .run(
                self.spec
                    .input_with_scratch(&mut frame, &mut self.rgba_scratch),
            )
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
    rgba_scratch: Vec<u8>,
}

type Selected = (usize, Box<dyn Runner>);

impl LadderSegmenter {
    pub fn new() -> Result<Self> {
        Self::with_rungs(rungs(
            runtime::environment().is_some(),
            runtime::gpu_available(),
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
            rgba_scratch: Vec::new(),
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
        let input = spec.input_with_scratch(&mut frame, &mut self.rgba_scratch);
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

/// The best mask this computer can compute: Apple Vision on macOS while it
/// keeps up, the ONNX ladder everywhere and after that.
pub enum PreferredSegmenter {
    #[cfg(target_os = "macos")]
    Vision(vision::VisionSegmenter),
    Ladder(LadderSegmenter),
}

impl PreferredSegmenter {
    pub fn new(ladder: LadderSegmenter) -> PreferredSegmenter {
        #[cfg(target_os = "macos")]
        {
            PreferredSegmenter::Vision(vision::VisionSegmenter::new(ladder))
        }
        #[cfg(not(target_os = "macos"))]
        {
            PreferredSegmenter::Ladder(ladder)
        }
    }
}

impl MaskInference for PreferredSegmenter {
    fn infer(&mut self, frame: I420Buffer) -> Result<Mask> {
        match self {
            #[cfg(target_os = "macos")]
            PreferredSegmenter::Vision(vision) => vision.infer(frame),
            PreferredSegmenter::Ladder(ladder) => ladder.infer(frame),
        }
    }

    fn accelerated(&self) -> bool {
        match self {
            #[cfg(target_os = "macos")]
            PreferredSegmenter::Vision(vision) => vision.accelerated(),
            PreferredSegmenter::Ladder(ladder) => ladder.accelerated(),
        }
    }

    fn model(&self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            PreferredSegmenter::Vision(vision) => vision.model(),
            PreferredSegmenter::Ladder(ladder) => ladder.model(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::model::Network;
    use super::*;
    use crate::camera::i420_from_rgba;

    const MIDDLE: ModelSpec = PP_HUMANSEG;
    const LARGE: ModelSpec = ModelSpec {
        name: "large",
        width: 512,
        height: 288,
        ..PP_HUMANSEG
    };

    struct Fixed(Duration, usize);

    impl Runner for Fixed {
        fn run(&mut self, _input: Vec<f32>) -> std::result::Result<Vec<f32>, String> {
            std::thread::sleep(self.0);
            Ok(vec![0.5; self.1])
        }
    }

    fn mock_runner(delay: Duration, spec: ModelSpec) -> Box<dyn Runner> {
        let planes = if spec.network == Network::PpHumanSeg {
            2
        } else {
            1
        };
        Box::new(Fixed(delay, planes * spec.width * spec.height))
    }

    fn frame() -> I420Buffer {
        i420_from_rgba(&vec![128u8; 64 * 36 * 4], 64, 36)
    }

    fn three_rungs() -> Vec<Rung> {
        [
            (MEDIAPIPE, Device::Cpu { threads: 1 }),
            (MIDDLE, Device::Gpu),
            (LARGE, Device::Gpu),
        ]
        .map(|(spec, device)| Rung { spec, device })
        .to_vec()
    }

    #[test]
    fn the_best_rung_within_budget_serves_the_first_frame() {
        let choose = |typical: Duration| {
            let mut ladder = LadderSegmenter::select_rung(
                three_rungs(),
                |rung| Ok(mock_runner(Duration::ZERO, rung.spec)),
                move |rung, _| {
                    Some(if rung.spec == LARGE {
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
        assert_eq!(choose(GPU_BUDGET).active(), LARGE);
        let mut small = choose(GPU_BUDGET * 2);
        for _ in 0..25 {
            assert_eq!(small.infer(frame()).unwrap().width, MIDDLE.width);
        }
        assert!(small.accelerated());
    }

    #[test]
    fn a_rung_over_budget_leaves_the_smallest_model() {
        let device = Device::Cpu { threads: 4 };
        let mut candidates = three_rungs();
        candidates.truncate(1);
        candidates.push(Rung {
            spec: MIDDLE,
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
        assert_eq!(ladder.infer(frame()).unwrap().width, LARGE.width);
        assert!(ladder.selection.is_none(), "it changes up only once");
    }

    #[test]
    fn sustained_overload_steps_down_until_a_model_keeps_up() {
        let mut ladder = LadderSegmenter {
            rungs: three_rungs(),
            runners: vec![
                Some(mock_runner(Duration::ZERO, MEDIAPIPE)),
                Some(mock_runner(Duration::ZERO, MIDDLE)),
                Some(mock_runner(Duration::ZERO, LARGE)),
            ],
            active: 2,
            selection: None,
            timings: VecDeque::new(),
            rgba_scratch: Vec::new(),
        };
        let slow = BEHIND + Duration::from_millis(5);
        for expected in [MIDDLE, MEDIAPIPE, MEDIAPIPE] {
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
                Some(mock_runner(Duration::ZERO, LARGE)),
            ],
            active: 2,
            selection: None,
            timings: VecDeque::new(),
            rgba_scratch: Vec::new(),
        };
        ladder.step_down(|_| Err("no memory".to_owned()));
        assert_eq!(ladder.active(), MEDIAPIPE);
    }

    #[test]
    fn one_model_serves_every_computer_with_onnx_runtime() {
        let devices = |onnx_runtime, gpu| {
            rungs(onnx_runtime, gpu)
                .iter()
                .map(|rung| (rung.spec, rung.device))
                .collect::<Vec<_>>()
        };
        let start = (MEDIAPIPE, Device::Cpu { threads: 1 });
        assert_eq!(devices(false, true), [start]);
        assert_eq!(devices(true, true), [start, (PP_HUMANSEG, Device::Gpu)]);
        assert_eq!(
            devices(true, false),
            [start, (PP_HUMANSEG, Device::Cpu { threads: 2 })]
        );
    }

    #[test]
    #[cfg(embedded_onnxruntime)]
    fn the_embedded_onnx_runtime_loads_and_offers_the_portrait_model() {
        let path = embedded::onnxruntime_path().expect("embedded onnxruntime extracts");
        assert!(
            ort::util::probe(&path).is_some_and(|version| version >= ort::MINOR_VERSION),
            "{} is too old for API {}",
            path.display(),
            ort::MINOR_VERSION
        );
        let available = rungs(runtime::environment().is_some(), false);
        let portrait = available
            .iter()
            .find(|rung| rung.spec == model::PP_HUMANSEG)
            .expect("the portrait model is offered");
        let loaded = runtime::runner(&portrait.spec, portrait.device);
        assert!(loaded.is_ok(), "{:?}", loaded.err());
    }

    #[test]
    fn every_ladder_model_runs_and_answers_one_value_per_cell() {
        let onnx_specs = if runtime::environment().is_some() {
            vec![MEDIAPIPE, PP_HUMANSEG]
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
    fn gpu_accelerator_runs_the_models_when_available() {
        if !runtime::gpu_available() {
            return;
        }
        let mut src = frame();
        for spec in [MEDIAPIPE, PP_HUMANSEG] {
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
