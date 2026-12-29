use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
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
const OVERLOAD_COOLDOWN_FRAMES: u32 = 500;
const RECOVERY_RESET_FRAMES: u32 = 500;
const MAX_OVERLOAD_TRIPS: u32 = 3;

static PROTOTYPE: Mutex<Option<DfTract>> = Mutex::new(None);
static PREPARE: Once = Once::new();
static HOOK_STAGE: Mutex<HookStage> = Mutex::new(HookStage::new());
static HOOK_CALLS: Mutex<HookCalls> = Mutex::new(HookCalls::new());
/// Both stages in one value, so the audio thread never sees half of a change.
static HOOK_WORK: AtomicU8 = AtomicU8::new(0);
static OVERLOADED: AtomicBool = AtomicBool::new(false);
static SILENCES: AtomicUsize = AtomicUsize::new(0);

/// Keeps the microphone silent while it lives, without waiting for a libwebrtc thread. Every
/// call shares the microphone, so a call next to this one is silent for that moment too.
pub(crate) struct MicrophoneSilence(());

impl MicrophoneSilence {
    pub(crate) fn start() -> Self {
        SILENCES.fetch_add(1, Ordering::SeqCst);
        webrtc_sys::noise_hook::set_capture_hook(Some(capture_hook));
        MicrophoneSilence(())
    }
}

impl Drop for MicrophoneSilence {
    fn drop(&mut self) {
        SILENCES.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn microphone_silenced() -> bool {
    SILENCES.load(Ordering::SeqCst) > 0
}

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

/// For the audio threads: `None` also while another one copies the model.
fn ready_model() -> Option<DfTract> {
    PROTOTYPE.try_lock().ok()?.as_ref().map(DfTract::fork)
}

/// What the capture hook does to the platform device track. WebRTC's own gain control and noise
/// suppression stay off there (`AudioSetup::start`), so each runs once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct HookWork {
    gain: bool,
    noise: bool,
}

impl HookWork {
    fn wanted(settings: MicSettings) -> HookWork {
        HookWork {
            gain: settings.uses_device_track() && settings.auto_gain,
            noise: settings.uses_device_track() && settings.ml_noise_suppression(),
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
        if overloaded {
            self.noise.process_fallback_ns(channel_index, samples);
        } else if self.noise.in_cooldown() {
            if channel_index == 0 {
                self.noise.tick_cooldown();
            }
            self.noise.process_fallback_ns(channel_index, samples);
        } else if let Some(elapsed) = self.noise.process_ml_only(channel_index, samples) {
            let _ = self.noise.over_budget(elapsed);
        } else {
            // 16/32 kHz headset or DeepFilterNet still loading:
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
    if microphone_silenced() {
        samples.fill(0.0);
        return;
    }
    let work = HookWork::armed();
    if work == HookWork::default() {
        return;
    }
    let Ok(mut stage) = HOOK_STAGE.try_lock() else {
        return;
    };
    stage.process(channel_index, samples, work, overloaded());
    if channel_index == 0 {
        with_pcm(&mut stage.pcm, samples, |pcm| {
            crate::voice_meter::SENT.hear(pcm);
            false
        });
    }
}

/// The calls that share the one capture hook.
struct HookCalls {
    next_id: u64,
    /// Of the calls that send, the one that started last comes last.
    calls: Vec<HookEntry>,
}

struct HookEntry {
    id: u64,
    work: HookWork,
    sends: bool,
}

impl HookCalls {
    const fn new() -> Self {
        HookCalls {
            next_id: 0,
            calls: Vec::new(),
        }
    }

    fn join(&mut self, work: HookWork) -> u64 {
        self.next_id += 1;
        self.calls.push(HookEntry {
            id: self.next_id,
            work,
            sends: false,
        });
        self.next_id
    }

    fn leave(&mut self, id: u64) {
        self.calls.retain(|call| call.id != id);
    }

    fn set_work(&mut self, id: u64, work: HookWork) {
        if let Some(call) = self.calls.iter_mut().find(|call| call.id == id) {
            call.work = work;
        }
    }

    fn set_sending(&mut self, id: u64, sends: bool) {
        let Some(index) = self.calls.iter().position(|call| call.id == id) else {
            return;
        };
        if self.calls[index].sends != sends {
            let mut call = self.calls.remove(index);
            call.sends = sends;
            self.calls.push(call);
        }
    }

    /// What the hook has to do now. `None` leaves it as it is, because no call sends.
    fn work(&self) -> Option<HookWork> {
        if self.calls.is_empty() {
            return Some(HookWork::default());
        }
        let sending = self.calls.iter().rfind(|call| call.sends);
        sending.map(|call| call.work)
    }
}

/// One call's place at the capture hook. All calls share the hook, and it does what the call wants
/// that started to send its device track last. When that call goes silent or ends, the hook goes
/// back to another call that sends. 16 kHz headsets, DeepFilterNet's warm-up and overloaded CPUs
/// fall back to WebRTC noise suppression inside the hook.
pub(crate) struct HookCall {
    id: u64,
}

impl HookCall {
    pub(crate) fn new(settings: MicSettings) -> Self {
        prepare_for(settings);
        let id = change_hook(|calls| {
            if calls.calls.is_empty() {
                // The software chain of the last call can have set this after that call left.
                OVERLOADED.store(false, Ordering::Relaxed);
                crate::incoming_noise::start_over();
            }
            calls.join(HookWork::wanted(settings))
        });
        HookCall { id }
    }

    pub(crate) fn set_mic(&self, settings: MicSettings) {
        prepare_for(settings);
        change_hook(|calls| calls.set_work(self.id, HookWork::wanted(settings)));
    }

    pub(crate) fn set_sending(&self, sends: bool) {
        change_hook(|calls| calls.set_sending(self.id, sends));
    }
}

impl Drop for HookCall {
    fn drop(&mut self) {
        change_hook(|calls| calls.leave(self.id));
    }
}

/// Changes the calls and the hook under one lock, so a call that ends cannot undo what the next
/// one set.
fn change_hook<T>(change: impl FnOnce(&mut HookCalls) -> T) -> T {
    let mut calls = HOOK_CALLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let changed = change(&mut calls);
    if let Some(work) = calls.work()
        && work != HookWork::armed()
    {
        HOOK_WORK.store(work.bits(), Ordering::Relaxed);
        // Stays installed without work: `MicrophoneSilence` may need it at any moment.
        webrtc_sys::noise_hook::set_capture_hook(Some(capture_hook));
    }
    if calls.calls.is_empty() {
        // After the hook is off, so later frames do not fill the new stage.
        OVERLOADED.store(false, Ordering::Relaxed);
        *HOOK_STAGE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = HookStage::new();
        crate::incoming_noise::start_over();
    }
    changed
}

fn prepare_for(settings: MicSettings) {
    if settings.ml_noise_suppression() {
        prepare();
    }
}

/// True once DeepFilterNet repeatedly ran over its frame budget without sustained recovery.
/// WebRTC noise suppression then takes over until the last call is gone.
pub fn overloaded() -> bool {
    OVERLOADED.load(Ordering::Relaxed)
}

#[derive(Default)]
struct FrameBudget {
    slow_frames: u32,
    fast_frames: u32,
    cooldown_frames: u32,
    trips: u32,
}

impl FrameBudget {
    const fn new() -> Self {
        FrameBudget {
            slow_frames: 0,
            fast_frames: 0,
            cooldown_frames: 0,
            trips: 0,
        }
    }

    fn record(&mut self, elapsed: Duration) -> bool {
        if elapsed > FRAME_BUDGET {
            self.fast_frames = 0;
            self.slow_frames += 1;
            if self.slow_frames >= SLOW_FRAME_LIMIT {
                self.slow_frames = 0;
                self.trips = self.trips.saturating_add(1);
                if self.trips >= MAX_OVERLOAD_TRIPS {
                    return true;
                }
                self.cooldown_frames = OVERLOAD_COOLDOWN_FRAMES;
            }
        } else {
            self.slow_frames = 0;
            if self.trips > 0 {
                self.fast_frames += 1;
                if self.fast_frames >= RECOVERY_RESET_FRAMES {
                    self.trips = 0;
                    self.fast_frames = 0;
                }
            }
        }
        false
    }

    fn in_cooldown(&self) -> bool {
        self.cooldown_frames > 0
    }

    fn tick_cooldown(&mut self) {
        self.cooldown_frames = self.cooldown_frames.saturating_sub(1);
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
    /// Excludes one-time model forking from the returned processing duration.
    pub(crate) fn process_ml_only(
        &mut self,
        channel_index: usize,
        samples: &mut [f32],
    ) -> Option<Duration> {
        if samples.len() != FRAME_SAMPLES {
            return None;
        }
        while self.channels.len() <= channel_index {
            self.channels.push(None);
        }
        let channel = &mut self.channels[channel_index];
        if channel.is_none() {
            *channel = ready_model();
        }
        let model = channel.as_mut()?;
        let started = Instant::now();
        self.input.clear();
        self.input
            .extend(samples.iter().map(|sample| sample / PCM_SCALE));
        self.output.resize(FRAME_SAMPLES, 0.0);
        let (Ok(noisy), Ok(enhanced)) = (
            ArrayView2::from_shape((1, FRAME_SAMPLES), &self.input),
            ArrayViewMut2::from_shape((1, FRAME_SAMPLES), &mut self.output),
        ) else {
            return None;
        };
        if model.process(noisy, enhanced).is_err() {
            return None;
        }
        for (sample, enhanced) in samples.iter_mut().zip(&self.output) {
            *sample = enhanced * PCM_SCALE;
        }
        Some(started.elapsed())
    }

    /// Single-stage WebRTC NS fallback for non-48 kHz headsets (e.g. 16 kHz Bluetooth/wireless HFP),
    /// while DeepFilterNet is warming up, during transient cooldown, or after CPU budget overload.
    pub(crate) fn process_fallback_ns(&mut self, channel_index: usize, samples: &mut [f32]) {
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

    pub(crate) fn process_fallback_ns_pcm(&mut self, channel_index: usize, samples: &mut [i16]) {
        let Some(sample_rate) = frame_sample_rate(samples.len()) else {
            return;
        };
        while self.fallback_ns.len() <= channel_index {
            self.fallback_ns.push(None);
        }
        let apm = self.fallback_ns[channel_index]
            .get_or_insert_with(|| AudioProcessingModule::new(false, false, false, true));
        let _ = apm.process_stream(samples, sample_rate, 1);
    }

    pub(crate) fn in_cooldown(&self) -> bool {
        self.budget.in_cooldown()
    }

    pub(crate) fn tick_cooldown(&mut self) {
        self.budget.tick_cooldown();
    }

    /// Drops the sound that the filters still hold and keeps the count of slow frames. The copies
    /// are made here, in the silence, and not with the first word after it.
    pub(crate) fn forget_sound(&mut self) {
        for model in self.channels.iter_mut().filter(|model| model.is_some()) {
            *model = ready_model();
        }
        for apm in self.fallback_ns.iter_mut().flatten() {
            *apm = AudioProcessingModule::new(false, false, false, true);
        }
    }

    #[cfg(test)]
    pub(crate) fn forget_budget(&mut self) {
        self.budget = FrameBudget::new();
    }

    pub fn process(&mut self, channel_index: usize, samples: &mut [f32]) {
        let _ = self.process_ml_only(channel_index, samples);
    }

    /// Reports when repeated slow bursts exhaust recovery, and remembers it for the microphone
    /// until the last call is gone.
    pub fn over_budget(&mut self, elapsed: Duration) -> bool {
        let over = self.exhausted(elapsed);
        if over {
            OVERLOADED.store(true, Ordering::Relaxed);
        }
        over
    }

    /// Like `over_budget`, for a stage that has nothing to do with the microphone.
    pub(crate) fn exhausted(&mut self, elapsed: Duration) -> bool {
        let over = self.budget.record(elapsed);
        if over || self.budget.in_cooldown() {
            // Drop paused model state so resuming never mixes pre-cooldown audio
            // (or another call's speech on the shared capture hook) into new frames.
            self.channels.clear();
        }
        over
    }

    pub(crate) fn process_pcm_timed(
        &mut self,
        channel_index: usize,
        samples: &mut [i16],
    ) -> Option<Duration> {
        let mut floats = std::mem::take(&mut self.pcm);
        floats.clear();
        floats.extend(samples.iter().map(|sample| f32::from(*sample)));
        let elapsed = self.process_ml_only(channel_index, &mut floats);
        if elapsed.is_some() {
            for (sample, processed) in samples.iter_mut().zip(&floats) {
                *sample = processed.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            }
        }
        self.pcm = floats;
        elapsed
    }

    pub fn process_pcm(&mut self, channel_index: usize, samples: &mut [i16]) {
        let _ = self.process_pcm_timed(channel_index, samples);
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
    fn a_silenced_microphone_stays_silent_until_the_last_one_lets_go() {
        let mut samples = vec![100.0; FRAME_SAMPLES];
        let (first, second) = (MicrophoneSilence::start(), MicrophoneSilence::start());
        drop(first);
        capture_hook(0, &mut samples);
        assert!(samples.iter().all(|sample| *sample == 0.0));
        drop(second);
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
    fn a_short_slow_stretch_is_tolerated_and_a_long_one_enters_cooldown() {
        let slow = FRAME_BUDGET * 2;
        let fast = FRAME_BUDGET / 2;
        let mut budget = FrameBudget::new();
        for _ in 1..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
            assert!(!budget.in_cooldown());
        }
        assert!(!budget.record(fast));
        assert!(!budget.in_cooldown());
        for _ in 1..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
            assert!(!budget.in_cooldown());
        }
        assert!(!budget.record(slow));
        assert!(budget.in_cooldown());
    }

    #[test]
    fn transient_slow_burst_recovers_after_cooldown_and_resets_trips() {
        let slow = FRAME_BUDGET * 2;
        let fast = FRAME_BUDGET / 2;
        let mut budget = FrameBudget::new();
        for _ in 0..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(budget.in_cooldown());
        for _ in 0..OVERLOAD_COOLDOWN_FRAMES {
            budget.tick_cooldown();
        }
        assert!(!budget.in_cooldown());
        for _ in 0..RECOVERY_RESET_FRAMES {
            assert!(!budget.record(fast));
        }
        // Sustained fast frames cleared the earlier trip, so trips is back to 0:
        // trip 1 and trip 2 must both cool down, and only trip 3 retires DeepFilterNet.
        for _ in 0..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(budget.in_cooldown());
        for _ in 0..OVERLOAD_COOLDOWN_FRAMES {
            budget.tick_cooldown();
        }
        assert!(!budget.in_cooldown());
        for _ in 0..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(budget.in_cooldown());
        for _ in 0..OVERLOAD_COOLDOWN_FRAMES {
            budget.tick_cooldown();
        }
        assert!(!budget.in_cooldown());
        for _ in 1..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(budget.record(slow));
    }

    #[test]
    fn overload_cooldown_clears_channel_models() {
        let mut stage = stage_with_model();
        assert!(!stage.channels.is_empty());
        for _ in 0..SLOW_FRAME_LIMIT {
            assert!(!stage.over_budget(FRAME_BUDGET * 2));
        }
        assert!(stage.in_cooldown());
        assert!(
            stage.channels.is_empty(),
            "cooldown must drop paused DeepFilterNet state so recovery starts clean"
        );
    }

    #[test]
    fn repeated_slow_bursts_without_recovery_retire_deep_filter() {
        let slow = FRAME_BUDGET * 2;
        let mut budget = FrameBudget::new();
        for trip in 1..MAX_OVERLOAD_TRIPS {
            for _ in 0..SLOW_FRAME_LIMIT {
                assert!(!budget.record(slow), "trip {trip} should cool down");
            }
            assert!(budget.in_cooldown());
            for _ in 0..OVERLOAD_COOLDOWN_FRAMES {
                budget.tick_cooldown();
            }
        }
        for _ in 1..SLOW_FRAME_LIMIT {
            assert!(!budget.record(slow));
        }
        assert!(budget.record(slow));
    }

    #[test]
    fn the_hook_follows_the_two_mic_switches_on_the_outgoing_device_track() {
        let work = |auto_gain, noise_suppression, music_mode| {
            let settings = MicSettings {
                auto_gain,
                noise_suppression,
                music_mode,
                ..MicSettings::default()
            };
            let work = HookWork::wanted(settings);
            (work.gain, work.noise)
        };
        assert_eq!(work(true, true, false), (true, true));
        assert_eq!(work(true, false, false), (true, false));
        assert_eq!(work(false, true, false), (false, true));
        assert_eq!(work(false, false, false), (false, false));
        assert_eq!(work(true, true, true), (false, false), "music mode");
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

    const BOTH: HookWork = HookWork {
        gain: true,
        noise: true,
    };
    const GAIN_ONLY: HookWork = HookWork {
        gain: true,
        noise: false,
    };

    #[test]
    fn the_hook_follows_the_call_that_started_to_send_last() {
        let mut calls = HookCalls::new();
        let first = calls.join(BOTH);
        assert_eq!(calls.work(), None, "a silent call leaves the hook alone");
        calls.set_sending(first, true);
        assert_eq!(calls.work(), Some(BOTH));

        // A consult call with other settings, next to the first call on hold.
        let consult = calls.join(GAIN_ONLY);
        assert_eq!(calls.work(), Some(BOTH), "it does not send yet");
        calls.set_sending(first, false);
        calls.set_sending(consult, true);
        assert_eq!(calls.work(), Some(GAIN_ONLY));
        calls.set_work(first, HookWork::default());
        assert_eq!(calls.work(), Some(GAIN_ONLY), "the first call is on hold");
        calls.set_work(first, BOTH);

        // The first call is back before the consult call has handled its hangup.
        calls.set_sending(first, true);
        calls.set_sending(consult, true);
        calls.set_work(consult, GAIN_ONLY);
        assert_eq!(calls.work(), Some(BOTH));
        calls.leave(consult);
        assert_eq!(calls.work(), Some(BOTH));
    }

    #[test]
    fn the_hook_goes_back_to_the_other_call_that_sends() {
        let mut calls = HookCalls::new();
        let first = calls.join(BOTH);
        let second = calls.join(GAIN_ONLY);
        calls.set_sending(first, true);
        calls.set_sending(second, true);
        assert_eq!(calls.work(), Some(GAIN_ONLY));
        calls.set_sending(second, false);
        assert_eq!(calls.work(), Some(BOTH));
        calls.set_sending(second, true);
        calls.leave(second);
        assert_eq!(calls.work(), Some(BOTH));
        calls.set_sending(first, false);
        assert_eq!(calls.work(), None);
        calls.leave(first);
        assert_eq!(calls.work(), Some(HookWork::default()));
    }

    #[test]
    fn a_call_that_sends_sets_the_hook_and_keeps_it_while_muted() {
        let auto = MicSettings::default();
        let call = HookCall::new(auto);
        call.set_sending(true);
        assert_eq!(HookWork::armed(), HookWork::wanted(auto));
        let gain_only = MicSettings {
            noise_suppression: false,
            ..auto
        };
        call.set_mic(gain_only);
        assert_eq!(HookWork::armed(), GAIN_ONLY);
        call.set_sending(false);
        assert_eq!(HookWork::armed(), GAIN_ONLY);
        // Nothing about the hook after the call: other tests hold a place at it too.
    }
}
