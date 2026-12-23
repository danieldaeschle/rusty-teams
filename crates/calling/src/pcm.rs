use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};

const MAX_QUEUED_SAMPLES: usize = SAMPLE_RATE as usize / 5;

#[derive(Clone, Default)]
pub struct SampleQueue {
    samples: Arc<Mutex<VecDeque<i16>>>,
}

impl SampleQueue {
    pub fn push(&self, samples: &[i16]) {
        let mut queued = self
            .samples
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        queued.extend(samples.iter().copied());
        let excess = queued.len().saturating_sub(MAX_QUEUED_SAMPLES);
        queued.drain(..excess);
    }

    /// Drops all but the newest 10 ms. What piled up before anyone read would stay as a delay.
    pub fn drop_backlog(&self) {
        let mut queued = self
            .samples
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let excess = queued.len().saturating_sub(FRAME_SAMPLES);
        queued.drain(..excess);
    }

    /// Returns a full 10 ms frame when enough samples are queued. Partial frames stay queued
    /// so AEC and the encoder never see zero-padded speech.
    pub fn next_frame(&self) -> Option<Vec<i16>> {
        let mut queued = self
            .samples
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queued.len() < FRAME_SAMPLES {
            return None;
        }
        Some(queued.drain(..FRAME_SAMPLES).collect())
    }
}

/// A channel joins the speech mix within this distance of the loudest channel...
const JOIN_BELOW_LOUDEST_DB: f32 = 12.0;
/// ...and leaves it only below this one, so a level near the edge does not flap.
const LEAVE_BELOW_LOUDEST_DB: f32 = 15.0;
/// The mix changes only while the loudest channel is at least this loud, and a channel joins only
/// at this level itself. Room noise in a pause sits around -60 to -50 dBFS and must not move
/// channels in or out, also not while the speech level is still decaying, or the noise floor steps
/// at every pause and every speech onset.
const SPEECH_LEVEL_DBFS: f32 = -45.0;
/// Weight of the newest block in the running channel level.
const LEVEL_SMOOTHING: f32 = 0.3;

/// How interleaved input becomes mono.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Downmix {
    /// Microphones on the software chain's cpal capture with music mode off: Linux and macOS
    /// while sharing computer sound, Windows only when the WASAPI communications capture fails
    /// (that capture opens mono and Windows downmixes). The device track does not pass here.
    /// Averages the channels that carry speech, so a mic on input 1 or input 2 of a multi-input
    /// interface keeps its full level instead of losing 6 dB to a silent input. The same signal
    /// on every channel also keeps its level.
    Speech,
    /// Music mode microphones and the computer sound loopback: the average of all channels, so
    /// stereo stays complete.
    Average,
}

/// Downmixes interleaved floats to mono and converts them to 48 kHz with linear interpolation.
pub struct MonoResampler {
    downmix: Downmix,
    step: f64,
    position: f64,
    previous: f32,
    channel_power: Vec<f32>,
    /// Scratch for the block power and then the levels, kept so the audio callback does not
    /// allocate.
    scratch: Vec<f32>,
    mixed: Vec<bool>,
}

impl MonoResampler {
    pub fn new(source_rate: u32, downmix: Downmix) -> Self {
        MonoResampler {
            downmix,
            step: f64::from(source_rate) / f64::from(SAMPLE_RATE),
            position: 0.0,
            previous: 0.0,
            channel_power: Vec::new(),
            scratch: Vec::new(),
            mixed: Vec::new(),
        }
    }

    pub fn convert(&mut self, interleaved: &[f32], channels: usize, output: &mut Vec<i16>) {
        let channels = channels.max(1);
        let speech = self.downmix == Downmix::Speech && channels > 1;
        if speech {
            self.update_mix(interleaved, channels);
        }
        let mixed_count = self.mixed.iter().filter(|&&mixed| mixed).count().max(1);
        for frame in interleaved.chunks_exact(channels) {
            let current = if speech {
                frame
                    .iter()
                    .zip(&self.mixed)
                    .filter(|(_, mixed)| **mixed)
                    .map(|(sample, _)| sample)
                    .sum::<f32>()
                    / mixed_count as f32
            } else {
                frame.iter().sum::<f32>() / channels as f32
            };
            while self.position < 1.0 {
                let value = self.previous + (current - self.previous) * self.position as f32;
                output.push((value.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16);
                self.position += self.step;
            }
            self.position -= 1.0;
            self.previous = current;
        }
    }

    /// Measures each channel on this block before it is mixed, so a silent input drops out at once.
    fn update_mix(&mut self, interleaved: &[f32], channels: usize) {
        let frames = interleaved.len() / channels;
        if frames == 0 {
            return;
        }
        if self.channel_power.len() != channels {
            self.channel_power = vec![0.0; channels];
            self.scratch = vec![0.0; channels];
            self.mixed = vec![true; channels];
        }
        self.scratch.fill(0.0);
        for frame in interleaved.chunks_exact(channels) {
            for (power, sample) in self.scratch.iter_mut().zip(frame) {
                *power += sample * sample;
            }
        }
        for (smoothed, block) in self.channel_power.iter_mut().zip(&mut self.scratch) {
            let power = *block / frames as f32;
            *smoothed = if *smoothed == 0.0 {
                power
            } else {
                *smoothed + (power - *smoothed) * LEVEL_SMOOTHING
            };
            *block = 10.0 * (*smoothed + 1e-12).log10();
        }
        let levels = &self.scratch;
        let loudest = levels.iter().copied().fold(f32::MIN, f32::max);
        if loudest < SPEECH_LEVEL_DBFS {
            return;
        }
        for (mixed, level) in self.mixed.iter_mut().zip(levels) {
            let below = loudest - level;
            if *mixed && below > LEAVE_BELOW_LOUDEST_DB {
                *mixed = false;
            } else if !*mixed && below <= JOIN_BELOW_LOUDEST_DB && *level >= SPEECH_LEVEL_DBFS {
                *mixed = true;
            }
        }
    }
}

pub fn i16_to_f32(samples: &[i16]) -> Vec<f32> {
    samples
        .iter()
        .map(|&sample| f32::from(sample) / f32::from(i16::MAX))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_backlog_keeps_the_newest_frame() {
        let queue = SampleQueue::default();
        queue.drop_backlog();
        assert_eq!(queue.next_frame(), None);
        queue.push(&vec![1; FRAME_SAMPLES * 3]);
        queue.push(&vec![2; FRAME_SAMPLES]);
        queue.drop_backlog();
        assert_eq!(queue.next_frame(), Some(vec![2; FRAME_SAMPLES]));
        assert_eq!(queue.next_frame(), None);
    }

    #[test]
    fn partial_frames_stay_queued_until_a_full_frame_is_ready() {
        let queue = SampleQueue::default();
        queue.push(&[1, 2, 3]);
        assert!(queue.next_frame().is_none());
        queue.push(&vec![4; FRAME_SAMPLES - 3]);
        let frame = queue.next_frame().expect("full frame");
        assert_eq!(frame.len(), FRAME_SAMPLES);
        assert_eq!(&frame[..4], &[1, 2, 3, 4]);
        assert!(queue.next_frame().is_none());
    }

    #[test]
    fn the_queue_drops_the_oldest_samples_when_the_reader_stalls() {
        let queue = SampleQueue::default();
        queue.push(&vec![1; MAX_QUEUED_SAMPLES]);
        queue.push(&vec![2; FRAME_SAMPLES]);
        let frame = queue.next_frame().expect("full frame");
        assert_eq!(frame[0], 1);
        let mut last = frame;
        for _ in 1..MAX_QUEUED_SAMPLES / FRAME_SAMPLES {
            last = queue.next_frame().expect("full frame");
        }
        assert_eq!(last[FRAME_SAMPLES - 1], 2);
    }

    #[test]
    fn stereo_at_24_khz_becomes_mono_at_48_khz() {
        let mut resampler = MonoResampler::new(24_000, Downmix::Average);
        let mut output = Vec::new();
        resampler.convert(&[0.5, 0.5].repeat(240), 2, &mut output);
        assert_eq!(output.len(), 480);
        assert!(
            output[10..]
                .iter()
                .all(|&sample| (sample - (0.5 * f32::from(i16::MAX)) as i16).abs() < 2)
        );
    }

    #[test]
    fn the_native_rate_passes_through() {
        let mut resampler = MonoResampler::new(48_000, Downmix::Speech);
        let mut output = Vec::new();
        resampler.convert(&[0.25; 480], 1, &mut output);
        assert_eq!(output.len(), 480);
    }

    fn settled(downmix: Downmix, frame: [f32; 2]) -> i16 {
        let mut resampler = MonoResampler::new(48_000, downmix);
        let mut output = Vec::new();
        for _ in 0..20 {
            output.clear();
            resampler.convert(&frame.repeat(480), 2, &mut output);
        }
        output[output.len() - 1]
    }

    fn level(value: f32) -> i16 {
        (value * f32::from(i16::MAX)) as i16
    }

    #[test]
    fn a_microphone_on_channel_one_keeps_its_full_level() {
        assert!((settled(Downmix::Speech, [0.5, 0.0]) - level(0.5)).abs() < 2);
    }

    #[test]
    fn a_microphone_on_channel_two_keeps_its_full_level() {
        assert!((settled(Downmix::Speech, [0.0, 0.5]) - level(0.5)).abs() < 2);
    }

    #[test]
    fn the_same_signal_on_both_channels_keeps_its_level() {
        assert!((settled(Downmix::Speech, [0.5, 0.5]) - level(0.5)).abs() < 2);
    }

    #[test]
    fn a_silent_channel_drops_out_from_the_first_block() {
        let mut resampler = MonoResampler::new(48_000, Downmix::Speech);
        let mut output = Vec::new();
        resampler.convert(&[0.5, 0.0].repeat(480), 2, &mut output);
        assert!(
            output[1..]
                .iter()
                .all(|&sample| (sample - level(0.5)).abs() < 2)
        );
    }

    #[test]
    fn a_channel_a_little_below_the_hysteresis_stays_mixed_without_flapping() {
        let mut resampler = MonoResampler::new(48_000, Downmix::Speech);
        let mut output = Vec::new();
        for _ in 0..20 {
            resampler.convert(&[0.5, 0.5].repeat(480), 2, &mut output);
        }
        // 13 dB below the loudest: out of the 12 dB entry range, inside the 15 dB exit range.
        let quieter = 0.5 * 10_f32.powf(-13.0 / 20.0);
        for _ in 0..20 {
            output.clear();
            resampler.convert(&[0.5, quieter].repeat(480), 2, &mut output);
        }
        let mixed = level((0.5 + quieter) / 2.0);
        assert!((output[output.len() - 1] - mixed).abs() < 2);
        for _ in 0..20 {
            output.clear();
            resampler.convert(&[0.5, 0.05].repeat(480), 2, &mut output);
        }
        assert!((output[output.len() - 1] - level(0.5)).abs() < 2);
    }

    fn feed(resampler: &mut MonoResampler, frame: [f32; 2], blocks: usize) -> i16 {
        let mut output = Vec::new();
        for _ in 0..blocks {
            output.clear();
            resampler.convert(&frame.repeat(480), 2, &mut output);
        }
        output[output.len() - 1]
    }

    fn dbfs(value: f32) -> f32 {
        10_f32.powf(value / 20.0)
    }

    #[test]
    fn pauses_with_uneven_room_noise_keep_the_speech_selection() {
        let mut resampler = MonoResampler::new(48_000, Downmix::Speech);
        feed(&mut resampler, [0.5, 0.0], 20);
        // Room noise below the speech level, louder on the unused input than on the mic.
        let (mic_noise, other_noise) = (dbfs(-58.0), dbfs(-52.0));
        let paused = feed(&mut resampler, [mic_noise, other_noise], 50);
        assert!(
            (paused - level(mic_noise)).abs() < 2,
            "the pause must not pull the other input into the mix: {paused}"
        );
        assert!((feed(&mut resampler, [0.5, other_noise], 20) - level(0.5)).abs() < 2);
    }

    #[test]
    fn speech_onset_after_a_pause_picks_the_speaking_channel() {
        let mut resampler = MonoResampler::new(48_000, Downmix::Speech);
        feed(&mut resampler, [0.5, 0.0], 20);
        feed(&mut resampler, [dbfs(-58.0), dbfs(-60.0)], 50);
        let onset = feed(&mut resampler, [dbfs(-58.0), 0.5], 20);
        assert!((onset - level(0.5)).abs() < 2, "{onset}");
    }

    #[test]
    fn music_mode_and_computer_sound_average_stereo() {
        assert!((settled(Downmix::Average, [0.5, 0.1]) - level(0.3)).abs() < 2);
    }
}
