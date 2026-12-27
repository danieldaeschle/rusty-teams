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
}
