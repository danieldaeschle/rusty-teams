use std::sync::atomic::{AtomicU32, Ordering};

use webrtc_sys::apm::GainProcessor;

/// The first call starts flat; quiet mics climb through adaptive AGC2.
const DEFAULT_GAIN_DB: f32 = 0.0;
const GAIN_CHANGE_DB_PER_SECOND: f32 = 6.0;
/// AGC2 alone settles speech about 4 dB below the level calls had with WebRTC's older AGC1.
const FIXED_GAIN_DB: f32 = 4.0;
/// AGC2 stops lifting speech once the noise behind it reaches this level. -50 is WebRTC's own
/// limit. A noise suppressor behind this stage takes at least 10 dB off the noise, so there the
/// limit is higher; at -50 a quiet microphone beside a fan stayed 8 dB too low.
const MAX_NOISE_DBFS: f32 = -50.0;
const MAX_NOISE_BEFORE_SUPPRESSION_DBFS: f32 = -40.0;
/// The next call may use a louder microphone, so a high gain is learned again.
const MAX_LEARNED_GAIN_DB: f32 = 12.0;
const SPEECH_FLOOR_DBFS: f32 = -55.0;
const MIN_SPEECH_FRAMES: u32 = 100;

static LEARNED_GAIN_DB: AtomicU32 = AtomicU32::new(DEFAULT_GAIN_DB.to_bits());

fn frame_dbfs(frame: &[i16]) -> f32 {
    let mean_square = frame
        .iter()
        .map(|sample| f32::from(*sample).powi(2))
        .sum::<f32>()
        / frame.len().max(1) as f32;
    10.0 * (mean_square / 32768.0_f32.powi(2) + 1e-12).log10()
}

/// The sample rate of a 10 ms mono frame, for the rates WebRTC's audio processing takes.
pub(crate) fn frame_sample_rate(frame_len: usize) -> Option<i32> {
    match frame_len {
        80 => Some(8_000),
        160 => Some(16_000),
        320 => Some(32_000),
        480 => Some(48_000),
        _ => None,
    }
}

/// WebRTC's AGC2, the gain control Chrome runs: adaptive digital gain, a small fixed gain and a
/// limiter on 10 ms mono frames. It runs before noise suppression, because DeepFilterNet drops
/// the speech of a quiet microphone as noise.
pub struct GainStage {
    module: GainProcessor,
    before_noise_suppression: bool,
    current_gain_db: f32,
    measured_gain_db_sum: f32,
    measured_frames: u32,
}

impl GainStage {
    /// Starts near the average gain of the last call, so the first words are not too quiet.
    pub fn new(before_noise_suppression: bool) -> GainStage {
        GainStage::starting_at(
            f32::from_bits(LEARNED_GAIN_DB.load(Ordering::Relaxed)),
            before_noise_suppression,
        )
    }

    pub(crate) fn starting_at(initial_gain_db: f32, before_noise_suppression: bool) -> GainStage {
        let max_noise_dbfs = if before_noise_suppression {
            MAX_NOISE_BEFORE_SUPPRESSION_DBFS
        } else {
            MAX_NOISE_DBFS
        };
        GainStage {
            module: GainProcessor::new(
                true,
                initial_gain_db,
                FIXED_GAIN_DB,
                GAIN_CHANGE_DB_PER_SECOND,
                max_noise_dbfs,
            ),
            before_noise_suppression,
            current_gain_db: initial_gain_db,
            measured_gain_db_sum: 0.0,
            measured_frames: 0,
        }
    }

    /// Follows the noise suppression switch during a call without losing the gain it has reached.
    pub(crate) fn set_before_noise_suppression(&mut self, before_noise_suppression: bool) {
        if self.before_noise_suppression != before_noise_suppression {
            *self = GainStage::starting_at(self.current_gain_db.max(0.0), before_noise_suppression);
        }
    }

    pub fn process(&mut self, frame: &mut [i16]) {
        let Some(sample_rate) = frame_sample_rate(frame.len()) else {
            return;
        };
        let input_dbfs = frame_dbfs(frame);
        let processed = self.module.process(frame, sample_rate);
        if processed && input_dbfs > SPEECH_FLOOR_DBFS {
            let gain_db = frame_dbfs(frame) - input_dbfs;
            self.current_gain_db += (gain_db - FIXED_GAIN_DB - self.current_gain_db) * 0.05;
            self.measured_gain_db_sum += gain_db;
            self.measured_frames += 1;
        }
    }

    /// The adaptive part only: AGC2 adds the fixed gain again in the next call.
    fn learned_gain_db(&self) -> Option<f32> {
        (self.measured_frames >= MIN_SPEECH_FRAMES)
            .then(|| self.measured_gain_db_sum / self.measured_frames as f32 - FIXED_GAIN_DB)
    }
}

impl Drop for GainStage {
    fn drop(&mut self) {
        if let Some(gain_db) = self.learned_gain_db() {
            LEARNED_GAIN_DB.store(
                gain_db.clamp(0.0, MAX_LEARNED_GAIN_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn expects_noise_suppression(stage: &GainStage) -> bool {
        stage.before_noise_suppression
    }

    /// Vowel-like sound with a syllable rhythm, so the speech detector of AGC2 follows it.
    pub(crate) fn speech(frame_index: usize, frame_len: usize, level_dbfs: f32) -> Vec<i16> {
        let sample_rate = (frame_len * 100) as f32;
        let amplitude = 32768.0 * 10.0_f32.powf(level_dbfs / 20.0);
        (0..frame_len)
            .map(|index| {
                let time = (frame_index * frame_len + index) as f32 / sample_rate;
                let voiced: f32 = (1..=20)
                    .map(|harmonic| {
                        let frequency = 130.0 * harmonic as f32;
                        let formant = (-((frequency - 700.0) / 400.0).powi(2)).exp() + 0.1;
                        formant * (std::f32::consts::TAU * frequency * time).sin()
                    })
                    .sum();
                let syllable = (std::f32::consts::TAU * 2.0 * time).sin().max(0.0);
                (voiced * syllable * amplitude) as i16
            })
            .collect()
    }

    /// Steady noise like a fan.
    fn add_noise(frame: &mut [i16], level_dbfs: f32, state: &mut u32) {
        let amplitude = 32768.0 * 10.0_f32.powf(level_dbfs / 20.0) * 3.0_f32.sqrt();
        for sample in frame {
            *state ^= *state << 13;
            *state ^= *state >> 17;
            *state ^= *state << 5;
            let noise = (*state as f32 / u32::MAX as f32 - 0.5) * 2.0 * amplitude;
            *sample = sample.saturating_add(noise as i16);
        }
    }

    /// Level before and after the stage over the last second of `seconds`.
    fn levels(frame_len: usize, level_dbfs: f32, seconds: usize) -> (f32, f32) {
        let mut stage = GainStage::starting_at(0.0, false);
        let (mut before, mut after) = (Vec::new(), Vec::new());
        for frame_index in 0..seconds * 100 {
            let mut frame = speech(frame_index, frame_len, level_dbfs);
            if frame_index >= (seconds - 1) * 100 {
                before.extend_from_slice(&frame);
            }
            stage.process(&mut frame);
            if frame_index >= (seconds - 1) * 100 {
                after.extend_from_slice(&frame);
            }
        }
        stage.measured_frames = 0;
        (frame_dbfs(&before), frame_dbfs(&after))
    }

    #[test]
    fn a_quiet_microphone_ends_up_near_the_level_of_a_normal_one() {
        for frame_len in [160, 320, 480] {
            let (quiet_before, quiet_after) = levels(frame_len, -42.0, 10);
            let (normal_before, normal_after) = levels(frame_len, -22.0, 10);
            assert!(
                normal_before - quiet_before > 18.0,
                "the inputs are 20 dB apart"
            );
            let normal_lift = normal_after - normal_before;
            assert!(
                (2.0..8.0).contains(&normal_lift),
                "{frame_len} samples: a normal microphone changes by {normal_lift:.1} dB"
            );
            assert!(
                (normal_after - quiet_after).abs() < 5.0,
                "{frame_len} samples: normal {normal_after:.1} dBFS, quiet {quiet_after:.1} dBFS"
            );
        }
    }

    #[test]
    fn odd_frame_lengths_pass_through() {
        let mut stage = GainStage::starting_at(0.0, false);
        let mut frame = vec![1000i16; 441];
        stage.process(&mut frame);
        assert_eq!(frame, vec![1000i16; 441]);
    }

    #[test]
    fn the_learned_gain_needs_a_second_of_speech_and_leaves_out_the_fixed_gain() {
        let mut stage = GainStage::starting_at(0.0, false);
        stage.measured_frames = 99;
        stage.measured_gain_db_sum = 99.0 * 15.0;
        assert_eq!(stage.learned_gain_db(), None);
        stage.measured_frames = 100;
        stage.measured_gain_db_sum = 100.0 * 15.0;
        assert_eq!(stage.learned_gain_db(), Some(15.0 - FIXED_GAIN_DB));
        stage.measured_frames = 0;
    }

    #[test]
    fn the_next_stage_starts_at_the_learned_gain_up_to_the_limit() {
        for (settled_db, expected_db) in [(7.0, 7.0), (25.0, MAX_LEARNED_GAIN_DB), (-6.0, 0.0)] {
            // Stages of tests that run in parallel store their gain too.
            let stored = (0..50).any(|_| {
                let mut stage = GainStage::starting_at(0.0, false);
                stage.measured_frames = 200;
                stage.measured_gain_db_sum = 200.0 * (settled_db + FIXED_GAIN_DB);
                drop(stage);
                (f32::from_bits(LEARNED_GAIN_DB.load(Ordering::Relaxed)) - expected_db).abs() < 0.01
            });
            assert!(stored, "{settled_db} dB");
        }
        LEARNED_GAIN_DB.store(DEFAULT_GAIN_DB.to_bits(), Ordering::Relaxed);
    }

    #[test]
    fn the_noise_switch_keeps_the_gain_reached_so_far() {
        let mut stage = GainStage::starting_at(0.0, true);
        let second = |stage: &mut GainStage, start: usize| {
            let mut after = Vec::new();
            for frame_index in start..start + 100 {
                let mut frame = speech(frame_index, 480, -42.0);
                stage.process(&mut frame);
                after.extend_from_slice(&frame);
            }
            frame_dbfs(&after)
        };
        for start in 0..9 {
            second(&mut stage, start * 100);
        }
        let before = second(&mut stage, 900);
        stage.set_before_noise_suppression(false);
        assert!(!stage.before_noise_suppression);
        let after = second(&mut stage, 1000);
        stage.measured_frames = 0;
        assert!(
            (after - before).abs() < 4.0,
            "before {before:.1} dBFS, after {after:.1} dBFS"
        );
    }

    #[test]
    fn steady_noise_holds_the_gain_back_less_when_it_is_suppressed_afterwards() {
        let settled = |before_noise_suppression| {
            let mut stage = GainStage::starting_at(0.0, before_noise_suppression);
            let mut state = 0x2545_f491_u32;
            let mut after = Vec::new();
            for frame_index in 0..1200 {
                let mut frame = speech(frame_index, 480, -42.0);
                add_noise(&mut frame, -57.0, &mut state);
                stage.process(&mut frame);
                if frame_index >= 1100 {
                    after.extend_from_slice(&frame);
                }
            }
            stage.measured_frames = 0;
            frame_dbfs(&after)
        };
        let (alone, before_suppression) = (settled(false), settled(true));
        assert!(
            before_suppression - alone > 4.0,
            "alone {alone:.1} dBFS, before noise suppression {before_suppression:.1} dBFS"
        );
    }
}
