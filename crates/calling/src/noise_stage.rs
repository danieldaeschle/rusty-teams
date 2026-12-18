use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use df::tract::{DfParams, DfTract, ReduceMask, RuntimeParams};
use libwebrtc::native::apm::AudioProcessingModule;
use ndarray::{ArrayView2, ArrayViewMut2};

use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};
use crate::gain_stage::{GainStage, frame_sample_rate};
use crate::mic_processing::MicSettings;

const PCM_SCALE: f32 = 32768.0;
const ATTENUATION_LIMIT_DB: f32 = 30.0;
const MIN_LOCAL_SNR_DB: f32 = -15.0;
const MAX_LOCAL_SNR_ERB_DB: f32 = 35.0;
const MAX_LOCAL_SNR_DF_DB: f32 = 35.0;
const WARM_UP_FRAMES: usize = 100;
const FRAME_BUDGET: Duration = Duration::from_millis(6);
const SLOW_FRAME_LIMIT: u32 = 5;

static PROTOTYPE: Mutex<Option<DfTract>> = Mutex::new(None);
static PREPARE: Once = Once::new();
static HOOK_STAGE: Mutex<HookStage> = Mutex::new(HookStage::new());
static HOOK_INSTALL: Mutex<()> = Mutex::new(());
/// Both stages in one value, so the audio thread never sees half of a change.
static HOOK_WORK: AtomicU8 = AtomicU8::new(0);
static OVERLOADED: AtomicBool = AtomicBool::new(false);

fn load_model() -> Option<DfTract> {
    let mut model = DfTract::new(DfParams::default(), &runtime_params(ATTENUATION_LIMIT_DB))
        .ok()
        .filter(|model| model.hop_size == FRAME_SAMPLES)?;
    warm_up(&mut model);
    Some(model)
}

/// A cold model that hears only noise for a few seconds drops the next sentence; a second of vowel-like sound first avoids that.
fn warm_up(model: &mut DfTract) {
    let mut enhanced = vec![0.0; FRAME_SAMPLES];
    for frame_index in 0..WARM_UP_FRAMES {
        let noisy = vowel_frame(frame_index);
        let (Ok(noisy), Ok(enhanced)) = (
            ArrayView2::from_shape((1, FRAME_SAMPLES), &noisy),
            ArrayViewMut2::from_shape((1, FRAME_SAMPLES), &mut enhanced),
        ) else {
            return;
        };
        let _ = model.process(noisy, enhanced);
    }
}

fn vowel_frame(frame_index: usize) -> Vec<f32> {
    let pitch = 110.0 + 40.0 * ((frame_index as f32) * 0.07).sin();
    (0..FRAME_SAMPLES)
        .map(|sample_index| {
            let time = (frame_index * FRAME_SAMPLES + sample_index) as f32 / SAMPLE_RATE as f32;
            (1..=30)
                .map(|harmonic| {
                    let frequency = pitch * harmonic as f32;
                    let formant = [700.0_f32, 1200.0, 2600.0]
                        .iter()
                        .map(|center| (-((frequency - center) / 150.0).powi(2)).exp())
                        .sum::<f32>()
                        + 0.05;
                    formant * (std::f32::consts::TAU * frequency * time).sin()
                })
                .sum::<f32>()
                * 0.03
        })
        .collect()
}

/// The deep-filter CLI defaults; the library defaults (-10 dB floor) drop quiet sentences after a noisy start.
fn runtime_params(attenuation_limit_db: f32) -> RuntimeParams {
    RuntimeParams::default_with_ch(1)
        .with_atten_lim(attenuation_limit_db)
        .with_thresholds(MIN_LOCAL_SNR_DB, MAX_LOCAL_SNR_ERB_DB, MAX_LOCAL_SNR_DF_DB)
        .with_mask_reduce(ReduceMask::MAX)
}

/// Builds the DeepFilterNet3 model off the audio thread; frames pass through unchanged until it is ready.
pub fn prepare() {
    PREPARE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("deep-filter-load".into())
            .spawn(|| {
                let model = load_model();
                *PROTOTYPE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = model;
            });
    });
}

pub fn is_ready() -> bool {
    PROTOTYPE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some()
}

fn ready_model() -> Option<DfTract> {
    PROTOTYPE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(DfTract::fork)
}

/// What the capture hook does to the platform device track. WebRTC's own gain control and noise
/// suppression stay off there (`AudioSetup::start`), so each runs once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct HookWork {
    gain: bool,
    noise: bool,
}

impl HookWork {
    fn wanted(settings: MicSettings, device_track_outgoing: bool) -> HookWork {
        let on_device_track = settings.uses_device_track() && device_track_outgoing;
        HookWork {
            gain: on_device_track && settings.auto_gain,
            noise: on_device_track && settings.ml_noise_suppression(),
        }
    }

    const GAIN: u8 = 1;
    const NOISE: u8 = 2;

    fn armed() -> HookWork {
        Self::from_bits(HOOK_WORK.load(Ordering::Relaxed))
    }

    fn from_bits(bits: u8) -> HookWork {
        HookWork {
            gain: bits & Self::GAIN != 0,
            noise: bits & Self::NOISE != 0,
        }
    }

    fn bits(self) -> u8 {
        (if self.gain { Self::GAIN } else { 0 }) | (if self.noise { Self::NOISE } else { 0 })
    }
}

/// The gain runs first: DeepFilterNet drops the speech of a quiet microphone as noise.
struct HookStage {
    gain: Vec<GainStage>,
    noise: NoiseStage,
    pcm: Vec<i16>,
}

impl HookStage {
    const fn new() -> Self {
        HookStage {
            gain: Vec::new(),
            noise: NoiseStage::new(),
            pcm: Vec::new(),
        }
    }

    fn process(
        &mut self,
        channel_index: usize,
        samples: &mut [f32],
        work: HookWork,
        overloaded: bool,
    ) {
        if work.gain {
            while self.gain.len() <= channel_index {
                self.gain.push(GainStage::new(work.noise));
            }
            let gain = &mut self.gain[channel_index];
            gain.set_before_noise_suppression(work.noise);
            with_pcm(&mut self.pcm, samples, |pcm| {
                gain.process(pcm);
                true
            });
        }
        if !work.noise {
            return;
        }
        let started = Instant::now();
        let used_ml = !overloaded && self.noise.process_ml_only(channel_index, samples);
        if used_ml {
            let _ = self.noise.over_budget(started.elapsed());
        } else {
            // 16/32 kHz headset, DeepFilterNet still loading, or CPU budget exceeded:
            // run single-stage WebRTC NS instead of leaving the track unfiltered.
            self.noise.process_fallback_ns(channel_index, samples);
        }
    }
}

/// Runs a 16-bit stage on the hook's float samples; they change only when the stage returns true.
fn with_pcm(pcm: &mut Vec<i16>, samples: &mut [f32], stage: impl FnOnce(&mut [i16]) -> bool) {
    pcm.clear();
    pcm.extend(samples.iter().map(|sample| {
        sample
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
    }));
    if stage(pcm) {
        for (sample, processed) in samples.iter_mut().zip(pcm.iter()) {
            *sample = f32::from(*processed);
        }
    }
}

fn capture_hook(channel_index: usize, samples: &mut [f32]) {
    let work = HookWork::armed();
    if work == HookWork::default() {
        return;
    }
    let Ok(mut stage) = HOOK_STAGE.try_lock() else {
        return;
    };
    stage.process(channel_index, samples, work, overloaded());
}

fn install_hook(work: HookWork) {
    // Two calls can do this at once, and the flags must match the hook.
    let _guard = HOOK_INSTALL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if work == HookWork::armed() {
        return;
    }
    HOOK_WORK.store(work.bits(), Ordering::Relaxed);
    let armed = work != HookWork::default();
    webrtc_sys::noise_hook::set_capture_hook(armed.then_some(capture_hook));
}

/// Arms the capture hook while the platform ADM device track is outgoing, with the stages the two
/// mic switches ask for. 16 kHz headsets, DeepFilterNet's warm-up and overloaded CPUs fall back to
/// WebRTC noise suppression inside the hook.
pub fn apply_for_outgoing(settings: MicSettings, device_track_outgoing: bool) {
    prepare_for(settings);
    install_hook(HookWork::wanted(settings, device_track_outgoing));
}

/// Loads DeepFilterNet if the settings want it, and leaves the hook as it is.
pub fn prepare_for(settings: MicSettings) {
    if settings.ml_noise_suppression() {
        prepare();
    }
}

/// True once the hook ran over its frame budget and switched itself off for this call.
pub fn overloaded() -> bool {
    OVERLOADED.load(Ordering::Relaxed)
}

pub fn clear() {
    install_hook(HookWork::default());
    OVERLOADED.store(false, Ordering::Relaxed);
    if let Ok(mut stage) = HOOK_STAGE.lock() {
        *stage = HookStage::new();
    }
}

#[derive(Default)]
struct FrameBudget {
    slow_frames: u32,
}

impl FrameBudget {
    const fn new() -> Self {
        FrameBudget { slow_frames: 0 }
    }

    fn record(&mut self, elapsed: Duration) -> bool {
        if elapsed > FRAME_BUDGET {
            self.slow_frames += 1;
        } else {
            self.slow_frames = 0;
        }
        self.slow_frames >= SLOW_FRAME_LIMIT
    }
}

pub struct NoiseStage {
    channels: Vec<Option<DfTract>>,
    fallback_ns: Vec<Option<AudioProcessingModule>>,
    fallback_pcm: Vec<i16>,
    input: Vec<f32>,
    output: Vec<f32>,
    pcm: Vec<f32>,
    budget: FrameBudget,
}

impl NoiseStage {
    pub const fn new() -> Self {
        NoiseStage {
            channels: Vec::new(),
            fallback_ns: Vec::new(),
            fallback_pcm: Vec::new(),
            input: Vec::new(),
            output: Vec::new(),
            pcm: Vec::new(),
            budget: FrameBudget::new(),
        }
    }

    /// Runs DeepFilterNet if the frame is 48 kHz (480 samples) and the model is loaded.
    /// Returns true if DeepFilterNet processed the frame.
    fn process_ml_only(&mut self, channel_index: usize, samples: &mut [f32]) -> bool {
        if samples.len() != FRAME_SAMPLES {
            return false;
        }
        while self.channels.len() <= channel_index {
            self.channels.push(None);
        }
        let channel = &mut self.channels[channel_index];
        if channel.is_none() {
            *channel = ready_model();
        }
        let Some(model) = channel.as_mut() else {
            return false;
        };
        self.input.clear();
        self.input
            .extend(samples.iter().map(|sample| sample / PCM_SCALE));
        self.output.resize(FRAME_SAMPLES, 0.0);
        let (Ok(noisy), Ok(enhanced)) = (
            ArrayView2::from_shape((1, FRAME_SAMPLES), &self.input),
            ArrayViewMut2::from_shape((1, FRAME_SAMPLES), &mut self.output),
        ) else {
            return false;
        };
        if model.process(noisy, enhanced).is_err() {
            return false;
        }
        for (sample, enhanced) in samples.iter_mut().zip(&self.output) {
            *sample = enhanced * PCM_SCALE;
        }
        true
    }

    /// Single-stage WebRTC NS fallback for non-48 kHz headsets (e.g. 16 kHz Bluetooth/wireless HFP),
    /// while DeepFilterNet is warming up, or after CPU budget overload.
    fn process_fallback_ns(&mut self, channel_index: usize, samples: &mut [f32]) {
        let Some(sample_rate) = frame_sample_rate(samples.len()) else {
            return;
        };
        while self.fallback_ns.len() <= channel_index {
            self.fallback_ns.push(None);
        }
        let apm = self.fallback_ns[channel_index]
            .get_or_insert_with(|| AudioProcessingModule::new(false, false, false, true));
        with_pcm(&mut self.fallback_pcm, samples, |pcm| {
            apm.process_stream(pcm, sample_rate, 1).is_ok()
        });
    }

    pub fn process(&mut self, channel_index: usize, samples: &mut [f32]) {
        let _ = self.process_ml_only(channel_index, samples);
    }

    /// Reports and remembers for this call when frames keep running over their budget.
    pub fn over_budget(&mut self, elapsed: Duration) -> bool {
        let over = self.budget.record(elapsed);
        if over {
            OVERLOADED.store(true, Ordering::Relaxed);
        }
        over
    }

    pub fn process_pcm(&mut self, channel_index: usize, samples: &mut [i16]) {
        let mut floats = std::mem::take(&mut self.pcm);
        floats.clear();
        floats.extend(samples.iter().map(|sample| f32::from(*sample)));
        self.process(channel_index, &mut floats);
        for (sample, processed) in samples.iter_mut().zip(&floats) {
            *sample = processed.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        }
        self.pcm = floats;
    }
}

impl Default for NoiseStage {
    fn default() -> Self {
        NoiseStage::new()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::gain_stage::tests::{expects_noise_suppression, speech};

    fn white_noise(frame_len: usize, amplitude: f32, state: &mut u32) -> Vec<f32> {
        (0..frame_len)
            .map(|_| {
                *state ^= *state << 13;
                *state ^= *state >> 17;
                *state ^= *state << 5;
                (*state as f32 / u32::MAX as f32 - 0.5) * 2.0 * amplitude
            })
            .collect()
    }

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32
    }

    /// Fewer frames than the overload limit: debug builds run DeepFilterNet over its budget.
    pub(crate) const FRAMES_BEFORE_OVERLOAD: usize = SLOW_FRAME_LIMIT as usize - 1;

    pub(crate) fn stage_with_model() -> NoiseStage {
        let model = load_model().expect("DeepFilterNet3 loads with a 10 ms hop at 48 kHz");
        NoiseStage {
            channels: vec![Some(model)],
            ..NoiseStage::new()
        }
    }

    #[test]
    fn white_noise_loses_most_of_its_energy() {
        let mut stage = stage_with_model();
        let mut state = 0x2545_f491_u32;
        let (mut before, mut after) = (0.0, 0.0);
        for frame_index in 0..200 {
            let mut frame = white_noise(FRAME_SAMPLES, 3000.0, &mut state);
            let input_energy = energy(&frame);
            stage.process(0, &mut frame);
            if frame_index >= 100 {
                before += input_energy;
                after += energy(&frame);
            }
        }
        assert!(after / before < 0.01, "energy ratio {}", after / before);
    }

    #[test]
    fn the_attenuation_limit_caps_what_the_model_removes() {
        let model = DfTract::new(DfParams::default(), &runtime_params(6.0)).unwrap();
        let mut stage = NoiseStage {
            channels: vec![Some(model)],
            ..NoiseStage::new()
        };
        let mut state = 0x1234_5678_u32;
        let (mut before, mut after) = (0.0, 0.0);
        for frame_index in 0..200 {
            let mut frame = white_noise(FRAME_SAMPLES, 3000.0, &mut state);
            let input_energy = energy(&frame);
            stage.process(0, &mut frame);
            if frame_index >= 100 {
                before += input_energy;
                after += energy(&frame);
            }
        }
        let ratio_db = 10.0 * (after / before).log10();
        assert!(
            (-7.5..=-4.5).contains(&ratio_db),
            "noise reduced by {ratio_db:.1} dB"
        );
    }

    #[test]
    fn other_frame_lengths_pass_through_unchanged() {
        let mut stage = stage_with_model();
        let mut state = 7_u32;
        for frame_len in [160, 441, FRAME_SAMPLES * 2] {
            let original = white_noise(frame_len, 3000.0, &mut state);
            let mut frame = original.clone();
            stage.process(0, &mut frame);
            assert_eq!(frame, original);
        }
    }

    #[test]
    fn deep_filter_keeps_up_with_real_time() {
        let mut stage = stage_with_model();
        let mut state = 11_u32;
        let frames = 300;
        let mut busy = Duration::ZERO;
        for _ in 0..frames {
            let mut frame = white_noise(FRAME_SAMPLES, 3000.0, &mut state);
            let started = Instant::now();
            stage.process(0, &mut frame);
            busy += started.elapsed();
        }
        let per_frame = busy / frames;
        eprintln!("deep filter per 10 ms frame: {per_frame:?}");
        assert!(per_frame < Duration::from_millis(if cfg!(debug_assertions) { 60 } else { 5 }));
    }

    #[test]
    fn a_short_slow_stretch_is_tolerated_and_a_long_one_trips_the_budget() {
        let slow = FRAME_BUDGET * 2;
        let fast = FRAME_BUDGET / 2;
        let mut budget = FrameBudget::new();
        for _ in 1..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(!budget.record(fast));
        for _ in 1..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(budget.record(slow));
    }

    #[test]
    fn the_hook_follows_the_two_mic_switches_on_the_outgoing_device_track() {
        let work = |auto_gain, noise_suppression, music_mode, outgoing| {
            let settings = MicSettings {
                auto_gain,
                noise_suppression,
                music_mode,
                ..MicSettings::default()
            };
            let work = HookWork::wanted(settings, outgoing);
            (work.gain, work.noise)
        };
        assert_eq!(work(true, true, false, true), (true, true));
        assert_eq!(work(true, false, false, true), (true, false));
        assert_eq!(work(false, true, false, true), (false, true));
        assert_eq!(work(false, false, false, true), (false, false));
        assert_eq!(work(true, true, true, true), (false, false), "music mode");
        assert_eq!(
            work(true, true, false, false),
            (false, false),
            "the software chain has its own stages"
        );
    }

    #[test]
    fn the_hook_lifts_a_quiet_microphone_with_gain_alone_and_leaves_it_with_both_off() {
        for frame_len in [160, FRAME_SAMPLES] {
            let gain_only = HookWork {
                gain: true,
                noise: false,
            };
            let mut stage = HookStage {
                gain: vec![GainStage::starting_at(0.0, true)],
                ..HookStage::new()
            };
            let (mut before, mut after) = (0.0, 0.0);
            for frame_index in 0..800 {
                let original: Vec<f32> = speech(frame_index, frame_len, -42.0)
                    .into_iter()
                    .map(f32::from)
                    .collect();
                let mut frame = original.clone();
                stage.process(0, &mut frame, HookWork::default(), false);
                assert_eq!(frame, original);
                stage.process(0, &mut frame, gain_only, false);
                assert!(!expects_noise_suppression(&stage.gain[0]));
                if frame_index >= 700 {
                    before += energy(&original);
                    after += energy(&frame);
                }
            }
            let lifted_db = 10.0 * (after / before).log10();
            assert!(lifted_db > 10.0, "{frame_len} samples: {lifted_db:.1} dB");
        }
    }

    #[test]
    fn with_both_switches_on_the_hook_lifts_the_voice_before_deep_filter() {
        let both = HookWork {
            gain: true,
            noise: true,
        };
        let mut hook = HookStage {
            gain: vec![GainStage::starting_at(12.0, false)],
            noise: stage_with_model(),
            pcm: Vec::new(),
        };
        let (mut gain, mut noise) = (GainStage::starting_at(12.0, true), stage_with_model());
        for frame_index in 0..FRAMES_BEFORE_OVERLOAD {
            let mut expected = speech(frame_index, FRAME_SAMPLES, -42.0);
            let mut frame: Vec<f32> = expected.iter().copied().map(f32::from).collect();
            gain.process(&mut expected);
            let mut expected: Vec<f32> = expected.into_iter().map(f32::from).collect();
            noise.process(0, &mut expected);
            hook.process(0, &mut frame, both, false);
            assert!(expects_noise_suppression(&hook.gain[0]));
            assert_eq!(frame, expected, "frame {frame_index}");
        }
    }

    #[test]
    fn both_stages_are_one_value_for_the_audio_thread() {
        for gain in [false, true] {
            for noise in [false, true] {
                let work = HookWork { gain, noise };
                assert_eq!(HookWork::from_bits(work.bits()), work);
            }
        }
    }

    #[test]
    fn the_hook_is_armed_again_after_another_call_and_on_overload_until_hangup() {
        let auto = MicSettings::default();
        clear();
        apply_for_outgoing(auto, true);
        assert_eq!(HookWork::armed(), HookWork::wanted(auto, true));

        // A consult call shares computer sound, then the held call resumes.
        apply_for_outgoing(auto, false);
        assert_eq!(HookWork::armed(), HookWork::default());
        apply_for_outgoing(auto, true);
        assert_eq!(HookWork::armed(), HookWork::wanted(auto, true));

        OVERLOADED.store(true, Ordering::Relaxed);
        apply_for_outgoing(auto, true);
        // The fallback WebRTC noise suppression runs inside the hook.
        assert!(HookWork::armed().noise);
        assert!(overloaded());

        clear();
        assert!(!overloaded());
        assert_eq!(HookWork::armed(), HookWork::default());
    }
}
