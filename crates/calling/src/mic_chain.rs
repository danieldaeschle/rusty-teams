use std::time::Instant;

use libwebrtc::native::apm::AudioProcessingModule;

use crate::audio::SAMPLE_RATE;
use crate::gain_stage::GainStage;
use crate::mic_processing::ApmConfig;
use crate::noise_stage::NoiseStage;
use crate::voice_high_pass::VoiceHighPass;
use crate::wav_dump::StageDumps;

/// Gain control follows `ApmConfig::gain_controller`, with or without noise suppression: an
/// adaptive AGC2 lifts a quiet mic. DeepFilterNet drops quiet laptop-mic speech as noise and takes
/// about 6 dB off reverberant speech, so with it the lift runs before it and an output stage after
/// it restores the level. Without DeepFilterNet there is no output stage: its boost of quiet frames
/// would lift room noise in speech pauses.
pub struct MicChain {
    processing: ApmConfig,
    high_pass: Option<VoiceHighPass>,
    front: Option<AudioProcessingModule>,
    ml_noise: Option<NoiseStage>,
    lift: Option<GainStage>,
    output_gain: Option<GainStage>,
    dumps: Option<StageDumps>,
}

impl MicChain {
    pub fn new(processing: ApmConfig, ml_noise: bool, dumps: Option<StageDumps>) -> MicChain {
        let ml_wanted = ml_noise;
        let ml_noise = ml_wanted && !crate::noise_stage::overloaded();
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
            lift: processing.gain_controller.then(GainStage::lift),
            output_gain: (processing.gain_controller && ml_noise).then(GainStage::output),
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
        if let Some(lift) = self.lift.as_mut() {
            lift.process(frame);
        }
        self.dump(3, frame);
        let mut over_budget = false;
        if let Some(noise_stage) = self.ml_noise.as_mut() {
            let started = Instant::now();
            noise_stage.process_pcm(0, frame);
            over_budget = noise_stage.over_budget(started.elapsed());
        }
        if let Some(output_gain) = self.output_gain.as_mut() {
            output_gain.process(frame);
        }
        if over_budget {
            self.fall_back_to_webrtc_noise_suppression();
        }
        self.dump(4, frame);
    }

    /// The output stage leaves with DeepFilterNet (ADR 0027): after the hand-over its pause boost
    /// would lift the room noise that WebRTC noise suppression leaves in. The lift stays, because
    /// gain control follows the gain switch alone.
    fn fall_back_to_webrtc_noise_suppression(&mut self) {
        self.ml_noise = None;
        self.output_gain = None;
        self.processing.noise_suppression = true;
        self.front = self.processing.front_module();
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
    use crate::mic_processing::MicSettings;

    #[test]
    fn a_slow_deep_filter_hands_over_to_webrtc_noise_suppression() {
        let auto = MicSettings::default();
        let mut chain = MicChain::new(auto.apm_config(), true, None);
        chain.fall_back_to_webrtc_noise_suppression();
        assert!(chain.ml_noise.is_none());
        assert!(chain.processing.noise_suppression);
        assert!(chain.front.is_some());
        assert!(
            chain.lift.is_some(),
            "gain control does not depend on DeepFilterNet"
        );
        assert!(
            chain.output_gain.is_none(),
            "without DeepFilterNet the pause boost would pump room noise"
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
        assert!(chain.lift.is_some());
        assert!(
            chain.output_gain.is_none(),
            "without DeepFilterNet the pause boost would pump room noise"
        );
    }

    #[test]
    fn auto_gain_off_drops_both_gain_stages() {
        let fixed = MicSettings {
            auto_gain: false,
            ..MicSettings::default()
        };
        let chain = MicChain::new(fixed.apm_config(), false, None);
        assert!(chain.lift.is_none() && chain.output_gain.is_none());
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
        assert!(chain.lift.is_none() && chain.output_gain.is_none());
        assert!(chain.high_pass.is_none() && chain.ml_noise.is_none());
    }
}
