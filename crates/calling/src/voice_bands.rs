use realfft::RealFftPlanner;

use crate::audio::SAMPLE_RATE;

pub const BANDS_HZ: [(f32, f32); 6] = [
    (50.0, 150.0),
    (150.0, 300.0),
    (300.0, 1_000.0),
    (1_000.0, 4_000.0),
    (4_000.0, 8_000.0),
    (8_000.0, 20_000.0),
];
const WINDOW: usize = 4096;
const HOP: usize = WINDOW / 2;
const SPEECH_GATE_DB: f32 = 30.0;
const ROLLOFF_SHARE: f64 = 0.99;
/// About -55 dBFS: the start of a call before anybody speaks is no speech.
const QUIETEST_SPEECH: f64 = 60.0 * 60.0 * WINDOW as f64;
const PAUSE_WINDOW: usize = 4_800;
const PAUSE_DBFS: f64 = -60.0;

/// Spectral shape of the speech in a recording: level does not matter, so a quieter copy of the
/// same voice scores the same.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceBands {
    /// Share of the speech power per band in `BANDS_HZ`, in dB (0 dB = all power in that band).
    pub share_db: [f32; BANDS_HZ.len()],
    /// Frequency below which 99 % of the speech power lies.
    pub rolloff_hz: f32,
    pub speech_seconds: f32,
    /// Average speech level in dBFS.
    pub speech_dbfs: f32,
}

impl VoiceBands {
    /// `None` when the recording holds less than one analysis window of sound.
    pub fn measure(samples: &[i16]) -> Option<VoiceBands> {
        let windows = analysis_windows(samples);
        let loudest = windows
            .iter()
            .map(|window| window.energy)
            .fold(0.0, f64::max);
        if loudest <= 0.0 {
            return None;
        }
        let gate = loudest * 10f64.powf(-f64::from(SPEECH_GATE_DB) / 10.0);
        let speech = windows.iter().filter(|window| window.energy >= gate);
        let mut total = Summed::default();
        for window in speech {
            total.add(window);
        }
        total.bands()
    }
}

/// The same for sound that comes in pieces, as in a call. The loudest window so far sets the gate.
#[derive(Default)]
pub struct RunningBands {
    loudest: f64,
    summed: Summed,
}

impl RunningBands {
    pub fn add(&mut self, samples: &[i16]) {
        for window in analysis_windows(samples) {
            self.loudest = self.loudest.max(window.energy);
            let gate = self.loudest * 10f64.powf(-f64::from(SPEECH_GATE_DB) / 10.0);
            if window.energy >= gate.max(QUIETEST_SPEECH) {
                self.summed.add(&window);
            }
        }
    }

    pub fn bands(&self) -> Option<VoiceBands> {
        self.summed.bands()
    }
}

#[derive(Default)]
struct Summed {
    spectrum: Vec<f64>,
    energy: f64,
    windows: usize,
}

impl Summed {
    fn add(&mut self, window: &Window) {
        self.spectrum.resize(WINDOW / 2 + 1, 0.0);
        for (total, bin) in self.spectrum.iter_mut().zip(&window.power) {
            *total += bin;
        }
        self.energy += window.energy;
        self.windows += 1;
    }

    fn bands(&self) -> Option<VoiceBands> {
        let spectrum = &self.spectrum;
        let total: f64 = spectrum.iter().sum();
        if total <= 0.0 {
            return None;
        }
        let share_db = BANDS_HZ.map(|(low, high)| {
            let band: f64 = spectrum
                .iter()
                .enumerate()
                .filter(|(bin, _)| (low..high).contains(&bin_hz(*bin)))
                .map(|(_, power)| power)
                .sum();
            (10.0 * (band / total + 1e-12).log10()) as f32
        });
        let mut cumulative = 0.0;
        let rolloff_bin = spectrum
            .iter()
            .position(|power| {
                cumulative += power;
                cumulative >= total * ROLLOFF_SHARE
            })
            .unwrap_or(spectrum.len() - 1);
        let mean_square = self.energy / self.windows as f64 / WINDOW as f64;
        Some(VoiceBands {
            share_db,
            rolloff_hz: bin_hz(rolloff_bin),
            speech_seconds: (self.windows * HOP) as f32 / SAMPLE_RATE as f32,
            speech_dbfs: (10.0 * (mean_square / 32768f64.powi(2) + 1e-12).log10()) as f32,
        })
    }
}

struct Window {
    energy: f64,
    power: Vec<f64>,
}

fn bin_hz(bin: usize) -> f32 {
    bin as f32 * SAMPLE_RATE as f32 / WINDOW as f32
}

fn analysis_windows(samples: &[i16]) -> Vec<Window> {
    let mut planner = RealFftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(WINDOW);
    let hann: Vec<f64> = (0..WINDOW)
        .map(|index| 0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / (WINDOW - 1) as f64).cos())
        .collect();
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    samples
        .windows(WINDOW)
        .step_by(HOP)
        .filter_map(|chunk| {
            let energy: f64 = chunk.iter().map(|&sample| f64::from(sample).powi(2)).sum();
            for ((slot, &sample), weight) in input.iter_mut().zip(chunk).zip(&hann) {
                *slot = f64::from(sample) * weight;
            }
            fft.process(&mut input, &mut output).ok()?;
            Some(Window {
                energy,
                power: output.iter().map(|value| value.norm_sqr()).collect(),
            })
        })
        .collect()
}

/// One side of the longest pause between sounds. `None` when there is no pause.
pub fn split_at_longest_pause(samples: &[i16], after: bool) -> Option<&[i16]> {
    let quiet = quiet_parts(samples);
    let (mut best_start, mut best_length, mut run_start) = (0, 0, None);
    let mut heard_sound = false;
    for (index, &is_quiet) in quiet.iter().enumerate() {
        match (is_quiet, run_start) {
            (true, None) if heard_sound => run_start = Some(index),
            (false, None) => heard_sound = true,
            (false, Some(start)) => {
                if index - start > best_length {
                    (best_start, best_length) = (start, index - start);
                }
                run_start = None;
            }
            _ => {}
        }
    }
    if best_length == 0 {
        return None;
    }
    Some(if after {
        &samples[((best_start + best_length) * PAUSE_WINDOW).min(samples.len())..]
    } else {
        &samples[..best_start * PAUSE_WINDOW]
    })
}

/// The recording from its first to its last sound. `None` when it holds less than a second of it.
pub fn without_quiet_ends(samples: &[i16]) -> Option<&[i16]> {
    let quiet = quiet_parts(samples);
    let sounds = quiet.iter().filter(|&&is_quiet| !is_quiet).count();
    if sounds * PAUSE_WINDOW < SAMPLE_RATE as usize {
        return None;
    }
    let first = quiet.iter().position(|&is_quiet| !is_quiet)?;
    let last = quiet.iter().rposition(|&is_quiet| !is_quiet)?;
    Some(&samples[first * PAUSE_WINDOW..((last + 1) * PAUSE_WINDOW).min(samples.len())])
}

fn quiet_parts(samples: &[i16]) -> Vec<bool> {
    samples
        .chunks(PAUSE_WINDOW)
        .map(|chunk| {
            let mean_square = chunk
                .iter()
                .map(|&sample| f64::from(sample).powi(2))
                .sum::<f64>()
                / chunk.len() as f64;
            10.0 * (mean_square / 32768f64.powi(2) + 1e-12).log10() < PAUSE_DBFS
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::SineGenerator;

    fn tone(frequency: f32, amplitude: f32, seconds: usize) -> Vec<i16> {
        let mut generator = SineGenerator::new(frequency, amplitude);
        (0..seconds * 100)
            .flat_map(|_| generator.next_frame())
            .collect()
    }

    #[test]
    fn a_tone_lands_in_its_band() {
        let bands = VoiceBands::measure(&tone(200.0, 0.3, 2)).unwrap();
        assert!(bands.share_db[1] > -0.5, "{:?}", bands.share_db);
        assert!(bands.share_db[3] < -40.0, "{:?}", bands.share_db);
        assert!(bands.rolloff_hz < 300.0);
    }

    #[test]
    fn level_does_not_change_the_shape() {
        let mixed = |amplitude: f32| -> Vec<i16> {
            tone(120.0, amplitude, 2)
                .iter()
                .zip(tone(2_000.0, amplitude, 2))
                .map(|(low, high)| low / 2 + high / 2)
                .collect()
        };
        let loud = VoiceBands::measure(&mixed(0.6)).unwrap();
        let quiet = VoiceBands::measure(&mixed(0.06)).unwrap();
        for (loud_db, quiet_db) in loud.share_db.iter().zip(quiet.share_db) {
            if *loud_db > -40.0 {
                assert!((loud_db - quiet_db).abs() < 0.1, "{loud_db} vs {quiet_db}");
            }
        }
        assert!((loud.speech_dbfs - quiet.speech_dbfs - 20.0).abs() < 0.5);
    }

    #[test]
    fn silence_between_words_is_left_out() {
        let mut samples = tone(1_000.0, 0.3, 1);
        samples.extend(vec![0; SAMPLE_RATE as usize * 3]);
        let bands = VoiceBands::measure(&samples).unwrap();
        assert!(bands.speech_seconds < 1.2, "{}", bands.speech_seconds);
    }

    #[test]
    fn silence_has_no_bands() {
        assert_eq!(VoiceBands::measure(&vec![0; WINDOW * 4]), None);
        assert_eq!(VoiceBands::measure(&[1, 2, 3]), None);
    }

    #[test]
    fn a_recording_splits_at_its_longest_pause_between_sounds() {
        let silence = |seconds: usize| vec![0; SAMPLE_RATE as usize * seconds];
        let recording = [
            silence(4),
            tone(1_000.0, 0.3, 1),
            silence(1),
            tone(1_000.0, 0.3, 1),
            silence(2),
            tone(200.0, 0.3, 3),
            silence(5),
        ]
        .concat();
        let second = SAMPLE_RATE as usize;
        let (before, after) = (
            split_at_longest_pause(&recording, false).unwrap(),
            split_at_longest_pause(&recording, true).unwrap(),
        );
        assert_eq!(before.len(), 7 * second);
        assert_eq!(after.len(), 8 * second);
        assert_eq!(split_at_longest_pause(&tone(1_000.0, 0.3, 2), true), None);
    }

    #[test]
    fn quiet_ends_are_cut_but_not_the_pauses_between() {
        let silence = |seconds: usize| vec![1; SAMPLE_RATE as usize * seconds];
        let word = tone(1_000.0, 0.3, 1);
        let recording = [
            silence(4),
            word.clone(),
            silence(2),
            word.clone(),
            silence(9),
        ]
        .concat();
        let second = SAMPLE_RATE as usize;
        let cut = without_quiet_ends(&recording).unwrap();
        assert_eq!(cut, &recording[4 * second..8 * second]);

        let click = [silence(5), word[..second / 5].to_vec(), silence(5)].concat();
        assert_eq!(without_quiet_ends(&click), None);
        assert_eq!(without_quiet_ends(&[]), None);
    }
}
