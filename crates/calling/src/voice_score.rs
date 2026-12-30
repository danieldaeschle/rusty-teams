//! For the `voice_score` example: scores how a recording sounds to people, from 1 to 5, with
//! Microsoft's DNSMOS P.835 model, as `dnsmos_local.py` of
//! <https://github.com/microsoft/DNS-Challenge> does. Two differences: silence at the ends of the
//! recording does not count, and every window is scored, where the script skips some from 17 s on
//! because of a rounding error. `scripts/voice-measure.sh` downloads the model.

use std::path::Path;

use tract_onnx::prelude::*;

use crate::audio::SAMPLE_RATE;
use crate::voice_bands::without_quiet_ends;

const MODEL_RATE: usize = 16_000;
/// 9.01 s, what the model takes in one go.
const MODEL_SAMPLES: usize = 144_160;
const DECIMATION: usize = SAMPLE_RATE as usize / MODEL_RATE;
const FILTER_HALF: isize = 96;
/// Low enough that nothing above the 8 kHz of the model's sound folds back into it.
const FILTER_CUTOFF_HZ: f64 = 7_600.0;

/// Mean opinion scores, 1 (bad) to 5 (excellent).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceScore {
    /// The voice itself.
    pub signal: f64,
    /// How little the background disturbs.
    pub background: f64,
    pub overall: f64,
}

pub struct VoiceScorer {
    model: Arc<TypedRunnableModel>,
}

impl VoiceScorer {
    pub fn load(model: &Path) -> TractResult<VoiceScorer> {
        let model = tract_onnx::onnx()
            .model_for_path(model)?
            .with_input_fact(0, f32::fact([1, MODEL_SAMPLES]).into())?
            .into_optimized()?
            .into_runnable()?;
        Ok(VoiceScorer { model })
    }

    /// 48 kHz mono. `None` when there is less than a second of sound.
    pub fn score(&self, samples: &[i16]) -> TractResult<Option<VoiceScore>> {
        let Some(samples) = without_quiet_ends(samples) else {
            return Ok(None);
        };
        let sound = to_model_rate(samples);
        let mut scores = Vec::new();
        for window in model_windows(sound) {
            let input = Tensor::from_shape(&[1, MODEL_SAMPLES], &window)?;
            let output = self.model.run(tvec!(input.into()))?;
            let raw = output[0].to_plain_array_view::<f32>()?;
            let raw: Vec<f64> = raw.iter().map(|&value| f64::from(value)).collect();
            scores.push(opinion_scores([raw[0], raw[1], raw[2]]));
        }
        Ok(Some(mean(&scores)))
    }
}

/// Windows of 9.01 s that start a second apart. A shorter recording is repeated until it fills one.
fn model_windows(mut sound: Vec<f32>) -> Vec<Vec<f32>> {
    while sound.len() < MODEL_SAMPLES {
        sound.extend_from_within(..);
    }
    let count = (sound.len() - MODEL_SAMPLES) / MODEL_RATE + 1;
    (0..count)
        .map(|index| sound[index * MODEL_RATE..][..MODEL_SAMPLES].to_vec())
        .collect()
}

/// Low-pass and keep every third sample.
fn to_model_rate(samples: &[i16]) -> Vec<f32> {
    let cutoff = 2.0 * FILTER_CUTOFF_HZ / f64::from(SAMPLE_RATE);
    let mut filter: Vec<f64> = (-FILTER_HALF..=FILTER_HALF)
        .map(|offset| {
            let x = std::f64::consts::PI * offset as f64 * cutoff;
            let sinc = if offset == 0 { 1.0 } else { x.sin() / x };
            let position = offset as f64 / (FILTER_HALF + 1) as f64;
            sinc * (0.5 + 0.5 * (std::f64::consts::PI * position).cos())
        })
        .collect();
    let sum: f64 = filter.iter().sum();
    filter.iter_mut().for_each(|weight| *weight /= sum);
    (0..samples.len())
        .step_by(DECIMATION)
        .map(|center| {
            let first = center as isize - FILTER_HALF;
            let filtered: f64 = filter
                .iter()
                .enumerate()
                .filter_map(|(index, weight)| {
                    let sample = samples.get(usize::try_from(first + index as isize).ok()?)?;
                    Some(f64::from(*sample) * weight)
                })
                .sum();
            (filtered / 32_768.0) as f32
        })
        .collect()
}

/// The model's raw signal, background and overall values on the scale of the listening tests.
fn opinion_scores([signal, background, overall]: [f64; 3]) -> VoiceScore {
    let curve =
        |[square, linear, constant]: [f64; 3], raw: f64| (square * raw + linear) * raw + constant;
    VoiceScore {
        signal: curve([-0.08397278, 1.22083953, 0.0052439], signal),
        background: curve([-0.13166888, 1.60915514, -0.39604546], background),
        overall: curve([-0.06766283, 1.11546468, 0.04602535], overall),
    }
}

fn mean(scores: &[VoiceScore]) -> VoiceScore {
    let of =
        |value: fn(&VoiceScore) -> f64| scores.iter().map(value).sum::<f64>() / scores.len() as f64;
    VoiceScore {
        signal: of(|score| score.signal),
        background: of(|score| score.background),
        overall: of(|score| score.overall),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::SineGenerator;

    fn tone(frequency: f32, seconds: usize) -> Vec<i16> {
        let mut generator = SineGenerator::new(frequency, 0.5);
        (0..seconds * 100)
            .flat_map(|_| generator.next_frame())
            .collect()
    }

    fn loudness(sound: &[f32]) -> f32 {
        let middle = &sound[sound.len() / 4..sound.len() * 3 / 4];
        (middle.iter().map(|value| value * value).sum::<f32>() / middle.len() as f32).sqrt()
    }

    #[test]
    fn speech_keeps_its_level_and_what_would_fold_back_is_gone() {
        let speech = to_model_rate(&tone(1_000.0, 1));
        assert_eq!(speech.len(), MODEL_RATE);
        let expected = 0.5 / 2f32.sqrt();
        assert!((loudness(&speech) - expected).abs() < 0.01 * expected);
        assert!(loudness(&to_model_rate(&tone(9_000.0, 1))) < 0.001);
    }

    #[test]
    fn a_short_recording_is_repeated_and_a_long_one_is_scored_every_second() {
        let short: Vec<f32> = (0..MODEL_RATE * 5).map(|index| index as f32).collect();
        let windows = model_windows(short.clone());
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].len(), MODEL_SAMPLES);
        assert_eq!(windows[0][short.len()], 0.0);

        let long: Vec<f32> = (0..MODEL_RATE * 12).map(|index| index as f32).collect();
        let starts: Vec<f32> = model_windows(long).iter().map(|window| window[0]).collect();
        assert_eq!(starts, [0.0, 16_000.0, 32_000.0]);

        let with_half_a_second = vec![0.0; MODEL_RATE * 21 / 2];
        assert_eq!(model_windows(with_half_a_second).len(), 2);
    }

    /// Computed with the polynomials of `dnsmos_local.py`.
    #[test]
    fn raw_values_move_to_the_scale_of_the_listening_tests() {
        let score = opinion_scores([4.0, 4.0, 4.0]);
        assert!((score.signal - 3.545_037_54).abs() < 1e-6, "{score:?}");
        assert!((score.background - 3.933_873_02).abs() < 1e-6, "{score:?}");
        assert!((score.overall - 3.425_278_79).abs() < 1e-6, "{score:?}");
    }

    /// The expected values come from the same sound, resampled with soxr, in ONNX Runtime. The filters differ a little.
    #[test]
    #[ignore = "needs the model: DNSMOS_MODEL=target/dnsmos/sig_bak_ovr.onnx"]
    fn the_model_gives_the_scores_of_the_published_script() {
        let model = std::env::var("DNSMOS_MODEL").expect("DNSMOS_MODEL");
        let scorer = VoiceScorer::load(Path::new(&model)).unwrap();
        let sound = tone(1_000.0, 12);
        let score = scorer.score(&sound).unwrap().unwrap();
        assert!((score.signal - 1.728).abs() < 0.05, "{score:?}");
        assert!((score.background - 2.134).abs() < 0.05, "{score:?}");
        assert!((score.overall - 1.436).abs() < 0.05, "{score:?}");

        let padded = [vec![0; 480_000], sound, vec![0; 480_000]].concat();
        assert_eq!(scorer.score(&padded).unwrap(), Some(score));
        assert_eq!(scorer.score(&[1; 480_000]).unwrap(), None);
    }
}
