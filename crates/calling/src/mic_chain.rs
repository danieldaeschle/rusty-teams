use libwebrtc::native::apm::AudioProcessingModule;

use crate::audio::SAMPLE_RATE;
use crate::gain_stage::GainStage;
use crate::mic_processing::ApmConfig;
use crate::noise_stage::NoiseStage;
use crate::voice_high_pass::VoiceHighPass;
use crate::wav_dump::StageDumps;

/// Gain control follows `ApmConfig::gain_controller`, with or without noise suppression. It is the
/// same single stage as on the device track (`noise_stage`), before DeepFilterNet.
pub struct MicChain {
    processing: ApmConfig,
    high_pass: Option<VoiceHighPass>,
    front: Option<AudioProcessingModule>,
    ml_noise: Option<NoiseStage>,
    gain: Option<GainStage>,
    dumps: Option<StageDumps>,
}

impl MicChain {
    pub fn new(processing: ApmConfig, ml_noise: bool, dumps: Option<StageDumps>) -> MicChain {
        MicChain::with_overload(
            processing,
            ml_noise,
            crate::noise_stage::overloaded(),
            dumps,
        )
    }

    fn with_overload(
        processing: ApmConfig,
        ml_wanted: bool,
        overloaded: bool,
        dumps: Option<StageDumps>,
    ) -> MicChain {
        let ml_noise = ml_wanted && !overloaded;
        if ml_noise {
            crate::noise_stage::prepare();
        }
        let processing = ApmConfig {
            noise_suppression: processing.noise_suppression || (ml_wanted && !ml_noise),
            ..processing
        };
        MicChain {
            processing,
            high_pass: processing.high_pass_filter.then(VoiceHighPass::new),
            front: processing.front_module(),
            ml_noise: ml_noise.then(NoiseStage::new),
            gain: processing.gain_controller.then(|| GainStage::new(ml_noise)),
            dumps,
        }
    }

    pub fn process_far_end(&mut self, frame: &mut [i16]) {
        self.dump(0, frame);
        if let Some(front) = self.front.as_mut() {
            let _ = front.process_reverse_stream(frame, SAMPLE_RATE as i32, 1);
        }
    }

    pub fn process(&mut self, frame: &mut [i16]) {
        self.dump(1, frame);
        if let Some(high_pass) = self.high_pass.as_mut() {
            high_pass.process(frame);
        }
        if let Some(front) = self.front.as_mut() {
            let _ = front.set_stream_delay_ms(40);
            let _ = front.process_stream(frame, SAMPLE_RATE as i32, 1);
        }
        self.dump(2, frame);
        if let Some(gain) = self.gain.as_mut() {
            gain.process(frame);
        }
        self.dump(3, frame);
        let mut over_budget = false;
        if let Some(noise_stage) = self.ml_noise.as_mut() {
            if noise_stage.in_cooldown() {
                noise_stage.tick_cooldown();
                noise_stage.process_fallback_ns_pcm(0, frame);
            } else if let Some(elapsed) = noise_stage.process_pcm_timed(0, frame) {
                over_budget = noise_stage.over_budget(elapsed);
            } else {
                noise_stage.process_fallback_ns_pcm(0, frame);
            }
        }
        if over_budget {
            self.fall_back_to_webrtc_noise_suppression();
        }
        self.dump(4, frame);
    }

    /// The gain stays, because it follows the gain switch alone. WebRTC noise suppression runs
    /// in front of it, so it gets the noise limit for an already cleaned signal.
    fn fall_back_to_webrtc_noise_suppression(&mut self) {
        self.ml_noise = None;
        self.processing.noise_suppression = true;
        self.front = self.processing.front_module();
        if let Some(gain) = self.gain.as_mut() {
            gain.set_before_noise_suppression(false);
        }
    }

    fn dump(&mut self, stage_index: usize, frame: &[i16]) {
        if let Some(dumps) = self.dumps.as_mut() {
            dumps.write(stage_index, frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gain_stage::tests::{expects_noise_suppression, speech};
    use crate::mic_processing::MicSettings;
    use crate::noise_stage::tests::{FRAMES_BEFORE_OVERLOAD, stage_with_model};

    #[test]
    fn a_slow_deep_filter_hands_over_to_webrtc_noise_suppression() {
        let auto = MicSettings::default();
        let mut chain = MicChain::with_overload(auto.apm_config(), true, false, None);
        assert!(chain.gain.as_ref().is_some_and(expects_noise_suppression));
        chain.fall_back_to_webrtc_noise_suppression();
        assert!(chain.ml_noise.is_none());
        assert!(chain.processing.noise_suppression);
        assert!(chain.front.is_some());
        assert!(
            chain
                .gain
                .as_ref()
                .is_some_and(|gain| !expects_noise_suppression(gain)),
            "gain control stays, behind WebRTC noise suppression now"
        );
    }

    #[test]
    fn gain_runs_without_noise_suppression() {
        let gain_only = MicSettings {
            noise_suppression: false,
            ..MicSettings::default()
        };
        let chain = MicChain::new(
            gain_only.apm_config(),
            gain_only.ml_noise_suppression(),
            None,
        );
        assert!(chain.ml_noise.is_none());
        assert!(chain.front.is_some());
        assert!(
            chain
                .gain
                .as_ref()
                .is_some_and(|gain| !expects_noise_suppression(gain))
        );
    }

    #[test]
    fn the_voice_is_lifted_before_deep_filter() {
        let gain_only = ApmConfig {
            echo_canceller: false,
            gain_controller: true,
            high_pass_filter: false,
            noise_suppression: false,
        };
        let mut chain = MicChain::with_overload(gain_only, true, false, None);
        assert!(chain.front.is_none());
        assert!(chain.gain.as_ref().is_some_and(expects_noise_suppression));
        chain.gain = Some(GainStage::starting_at(12.0, true));
        chain.ml_noise = Some(stage_with_model());
        let (mut gain, mut noise) = (GainStage::starting_at(12.0, true), stage_with_model());
        for frame_index in 0..FRAMES_BEFORE_OVERLOAD {
            let mut frame = speech(frame_index, crate::audio::FRAME_SAMPLES, -42.0);
            let mut expected = frame.clone();
            gain.process(&mut expected);
            noise.process_pcm(0, &mut expected);
            chain.process(&mut frame);
            assert_eq!(frame, expected, "frame {frame_index}");
        }
    }

    #[test]
    fn auto_gain_off_drops_the_gain_stage() {
        let fixed = MicSettings {
            auto_gain: false,
            ..MicSettings::default()
        };
        let chain = MicChain::new(fixed.apm_config(), false, None);
        assert!(chain.gain.is_none());
    }

    #[test]
    fn gain_and_noise_suppression_off_keep_echo_cancellation() {
        let off = MicSettings {
            auto_gain: false,
            noise_suppression: false,
            ..MicSettings::default()
        };
        let chain = MicChain::new(off.apm_config(), off.ml_noise_suppression(), None);
        assert!(chain.front.is_some());
        assert!(chain.gain.is_none());
        assert!(chain.high_pass.is_none() && chain.ml_noise.is_none());
    }
}
