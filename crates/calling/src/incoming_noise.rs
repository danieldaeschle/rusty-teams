//! Noise suppression on what the other people send, before it reaches the speaker. Teams only
//! suppresses noise where it is recorded.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::noise_stage::{NoiseStage, prepare};

/// A longer break is a new call. The filter must not start with the voices of the last one.
const BREAK: Duration = Duration::from_secs(1);

static ON: AtomicBool = AtomicBool::new(false);
static STAGE: Mutex<IncomingStage> = Mutex::new(IncomingStage::new());

/// Counts for every call of the app, also a running one.
pub fn set_incoming_noise_suppression(on: bool) {
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    webrtc_sys::playout_hook::set_playout_hook(on.then_some(playout_hook as _));
    if !on {
        *STAGE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = IncomingStage::new();
    }
}

/// On the thread that fills the speaker, so it never waits for another one.
fn playout_hook(samples: &mut [i16], channels: usize) {
    if let Ok(mut stage) = STAGE.try_lock() {
        stage.process(samples, channels, Instant::now());
    }
}

/// All voices arrive mixed, and Teams sends them as mono. Computer sound that somebody shares is
/// in the same mix.
struct IncomingStage {
    noise: NoiseStage,
    /// This computer is too slow for the model. The microphone keeps its own count.
    overloaded: bool,
    heard: Option<Instant>,
    mono: Vec<f32>,
}

impl IncomingStage {
    const fn new() -> Self {
        IncomingStage {
            noise: NoiseStage::new(),
            overloaded: false,
            heard: None,
            mono: Vec::new(),
        }
    }

    fn process(&mut self, samples: &mut [i16], channels: usize, now: Instant) {
        if channels == 0 {
            return;
        }
        if self.heard.is_none_or(|heard| now - heard > BREAK) {
            // Loaded with the first call, not with the setting: the model takes memory.
            prepare();
            *self = IncomingStage {
                mono: std::mem::take(&mut self.mono),
                ..IncomingStage::new()
            };
        }
        self.heard = Some(now);
        self.mono.clear();
        self.mono
            .extend(samples.chunks_exact(channels).map(|frame| {
                frame.iter().map(|sample| f32::from(*sample)).sum::<f32>() / channels as f32
            }));
        self.clean();
        for (frame, cleaned) in samples.chunks_exact_mut(channels).zip(&self.mono) {
            frame.fill(cleaned.round() as i16);
        }
    }

    /// The same order as for the microphone: DeepFilterNet, and WebRTC's noise suppression while
    /// it loads, for other sample rates and on a computer that is too slow.
    fn clean(&mut self) {
        if self.noise.in_cooldown() {
            self.noise.tick_cooldown();
        } else if !self.overloaded
            && let Some(elapsed) = self.noise.process_ml_only(0, &mut self.mono)
        {
            self.overloaded = self.noise.exhausted(elapsed);
            return;
        }
        self.noise.process_fallback_ns(0, &mut self.mono);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FRAME_SAMPLES;
    use crate::gain_stage::tests::speech;
    use crate::noise_stage::overloaded;
    use crate::noise_stage::tests::stage_with_model;

    fn noise(state: &mut u32) -> i16 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        ((*state as f32 / u32::MAX as f32 - 0.5) * 6000.0) as i16
    }

    fn energy(samples: &[i16]) -> f32 {
        samples.iter().map(|s| f32::from(*s).powi(2)).sum::<f32>() / samples.len() as f32
    }

    fn with_model(now: Instant) -> IncomingStage {
        IncomingStage {
            noise: stage_with_model(),
            heard: Some(now),
            ..IncomingStage::new()
        }
    }

    /// Without the budget: debug builds run DeepFilterNet over it.
    fn unhurried(stage: &mut IncomingStage, samples: &mut [i16], channels: usize, now: Instant) {
        stage.process(samples, channels, now);
        stage.noise.forget_budget();
    }

    #[test]
    fn noise_from_the_others_goes_and_both_speakers_get_the_same() {
        let now = Instant::now();
        let mut stage = with_model(now);
        let (mut state, mut before, mut after) = (0x2545_f491_u32, 0.0, 0.0);
        for index in 0..200 {
            let mut frame: Vec<i16> = (0..FRAME_SAMPLES)
                .flat_map(|_| [noise(&mut state); 2])
                .collect();
            let input = energy(&frame);
            unhurried(&mut stage, &mut frame, 2, now);
            assert!(frame.chunks_exact(2).all(|pair| pair[0] == pair[1]));
            if index >= 100 {
                before += input;
                after += energy(&frame);
            }
        }
        assert!(after / before < 0.01, "energy ratio {}", after / before);
    }

    #[test]
    fn a_voice_stays_as_loud_as_it_was() {
        let now = Instant::now();
        let mut stage = with_model(now);
        let (mut before, mut after) = (0.0, 0.0);
        for index in 0..300 {
            let mut frame = speech(index, FRAME_SAMPLES, -22.0);
            let input = energy(&frame);
            unhurried(&mut stage, &mut frame, 1, now);
            if index >= 100 {
                before += input;
                after += energy(&frame);
            }
        }
        let change_db = 10.0 * (after / before).log10();
        assert!(
            change_db.abs() < 3.0,
            "the voice changed by {change_db:.1} dB"
        );
    }

    #[test]
    fn a_new_call_does_not_start_with_the_voices_of_the_last_one() {
        let now = Instant::now();
        let mut stage = with_model(now);
        stage.overloaded = true;
        let mut frame = vec![100; FRAME_SAMPLES];
        stage.process(&mut frame, 1, now + BREAK);
        assert!(stage.overloaded, "the same call goes on");
        stage.process(&mut frame, 1, now + BREAK * 3);
        assert!(!stage.overloaded);
    }

    #[test]
    fn a_slow_computer_gets_the_simple_filter_and_the_microphone_keeps_its_own() {
        let now = Instant::now();
        let mut stage = with_model(now);
        stage.overloaded = true;
        let (mut state, mut before, mut after) = (0x1234_5678_u32, 0.0, 0.0);
        for index in 0..300 {
            let mut frame: Vec<i16> = (0..FRAME_SAMPLES).map(|_| noise(&mut state)).collect();
            let input = energy(&frame);
            stage.process(&mut frame, 1, now);
            if index >= 200 {
                before += input;
                after += energy(&frame);
            }
        }
        assert!(after / before < 0.3, "energy ratio {}", after / before);
        assert!(after > 0.0);
        while !stage.noise.exhausted(Duration::from_secs(1)) {
            while stage.noise.in_cooldown() {
                stage.noise.tick_cooldown();
            }
        }
        assert!(!overloaded(), "the microphone has its own count");
    }

    #[test]
    fn sound_at_another_rate_is_filtered_too() {
        let now = Instant::now();
        let mut stage = with_model(now);
        let (mut state, mut before, mut after) = (0x0bad_cafe_u32, 0.0, 0.0);
        for index in 0..300 {
            let mut frame: Vec<i16> = (0..160).map(|_| noise(&mut state)).collect();
            let input = energy(&frame);
            stage.process(&mut frame, 1, now);
            if index >= 200 {
                before += input;
                after += energy(&frame);
            }
        }
        assert!(after / before < 0.3, "energy ratio {}", after / before);
    }
}
