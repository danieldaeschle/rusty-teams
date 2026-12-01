use libwebrtc::native::apm::AudioProcessingModule;

/// What noise suppression removes while it is on. Teams also offers "Voice isolation", which
/// needs a voice profile of the speaker; Rusty cannot isolate one speaker, so it is not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NoiseMode {
    /// DeepFilterNet removes background noise. When the CPU cannot keep up, the call falls back
    /// to WebRTC's classical noise suppression by itself (`noise_stage` hook and `MicChain`).
    #[default]
    BackgroundNoiseOnly,
}

impl NoiseMode {
    pub const ALL: [NoiseMode; 1] = [NoiseMode::BackgroundNoiseOnly];

    pub fn key(self) -> &'static str {
        match self {
            NoiseMode::BackgroundNoiseOnly => "background",
        }
    }

    pub fn from_key(key: &str) -> Option<NoiseMode> {
        NoiseMode::ALL.into_iter().find(|mode| mode.key() == key)
    }
}

/// Mirrors Teams Settings > Devices: "Automatically adjust mic sensitivity" and "Noise
/// suppression" are independent switches, and music mode turns the processing off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MicSettings {
    pub auto_gain: bool,
    pub noise_suppression: bool,
    pub noise_mode: NoiseMode,
    pub music_mode: bool,
}

impl Default for MicSettings {
    fn default() -> Self {
        MicSettings {
            auto_gain: true,
            noise_suppression: true,
            noise_mode: NoiseMode::default(),
            music_mode: false,
        }
    }
}

/// WebRTC `AudioOptions` of a platform ADM device track. Echo cancellation is always on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceTrackOptions {
    pub noise_suppression: bool,
    pub auto_gain_control: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApmConfig {
    pub echo_canceller: bool,
    pub gain_controller: bool,
    pub high_pass_filter: bool,
    pub noise_suppression: bool,
}

impl ApmConfig {
    pub fn front_module(self) -> Option<AudioProcessingModule> {
        (self.echo_canceller || self.noise_suppression).then(|| {
            AudioProcessingModule::new(self.echo_canceller, false, false, self.noise_suppression)
        })
    }
}

impl MicSettings {
    /// Processing for the software chain. Echo cancellation is always on, as in Teams, where it
    /// cannot be turned off; the far end reaches it through `MicChain::process_far_end`.
    /// Gain control follows `auto_gain` alone, so turning noise suppression off no longer drops
    /// the level of a quiet microphone.
    pub fn apm_config(self) -> ApmConfig {
        if self.music_mode {
            return ApmConfig {
                echo_canceller: true,
                gain_controller: false,
                high_pass_filter: false,
                noise_suppression: false,
            };
        }
        ApmConfig {
            echo_canceller: true,
            gain_controller: self.auto_gain,
            high_pass_filter: self.noise_suppression,
            noise_suppression: false,
        }
    }

    /// Everything but music mode uses the native WebRTC platform ADM device track on every
    /// desktop OS (WASAPI2/CoreAudio on Windows, Pulse/PipeWire on Linux, CoreAudio on macOS),
    /// like Teams in the browser, whose getUserMedia constraints map onto WebRTC's own echo
    /// cancellation, gain control and noise suppression. Music mode runs the software chain
    /// (ADR 0026).
    pub fn uses_device_track(self) -> bool {
        !self.music_mode
    }

    /// WebRTC options of the device track. Gain control follows `auto_gain`. WebRTC noise
    /// suppression runs under DeepFilterNet on Linux and macOS; Windows leaves it off so
    /// DeepFilterNet runs alone on the capture hook.
    pub fn device_track_options(self) -> DeviceTrackOptions {
        DeviceTrackOptions {
            noise_suppression: self.noise_suppression && !cfg!(windows),
            auto_gain_control: self.auto_gain,
        }
    }

    pub fn ml_noise_suppression(self) -> bool {
        !self.music_mode
            && self.noise_suppression
            && self.noise_mode == NoiseMode::BackgroundNoiseOnly
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(auto_gain: bool, noise_suppression: bool, music_mode: bool) -> MicSettings {
        MicSettings {
            auto_gain,
            noise_suppression,
            noise_mode: NoiseMode::BackgroundNoiseOnly,
            music_mode,
        }
    }

    #[test]
    fn defaults_match_teams_gain_on_and_background_noise_suppression() {
        assert_eq!(MicSettings::default(), mic(true, true, false));
    }

    #[test]
    fn noise_suppression_on_uses_the_device_track_with_the_ml_stage() {
        let settings = MicSettings::default();
        assert!(settings.uses_device_track());
        assert!(settings.ml_noise_suppression());
        assert_eq!(
            settings.apm_config(),
            ApmConfig {
                echo_canceller: true,
                gain_controller: true,
                high_pass_filter: true,
                noise_suppression: false
            }
        );
    }

    #[test]
    fn noise_suppression_on_without_auto_gain_keeps_the_device_track_and_drops_gain() {
        let settings = mic(false, true, false);
        assert!(settings.uses_device_track());
        assert!(settings.ml_noise_suppression());
        assert_eq!(
            settings.apm_config(),
            ApmConfig {
                echo_canceller: true,
                gain_controller: false,
                high_pass_filter: true,
                noise_suppression: false
            }
        );
    }

    #[test]
    fn gain_stays_on_when_noise_suppression_is_off() {
        let settings = mic(true, false, false);
        assert!(settings.uses_device_track());
        assert_eq!(
            settings.device_track_options(),
            DeviceTrackOptions {
                noise_suppression: false,
                auto_gain_control: true
            }
        );
        assert!(!settings.ml_noise_suppression());
        assert_eq!(
            settings.apm_config(),
            ApmConfig {
                echo_canceller: true,
                gain_controller: true,
                high_pass_filter: false,
                noise_suppression: false
            }
        );
    }

    #[test]
    fn both_off_keep_the_device_track_with_only_echo_cancellation() {
        let settings = mic(false, false, false);
        assert!(settings.uses_device_track());
        assert_eq!(
            settings.device_track_options(),
            DeviceTrackOptions {
                noise_suppression: false,
                auto_gain_control: false
            }
        );
        assert_eq!(
            settings.apm_config(),
            ApmConfig {
                echo_canceller: true,
                gain_controller: false,
                high_pass_filter: false,
                noise_suppression: false
            }
        );
        assert!(settings.apm_config().front_module().is_some());
    }

    #[test]
    fn only_music_mode_leaves_the_device_track() {
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                assert!(mic(auto_gain, noise_suppression, false).uses_device_track());
                assert!(!mic(auto_gain, noise_suppression, true).uses_device_track());
            }
        }
    }

    #[test]
    fn device_track_options_follow_both_switches() {
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                let options = mic(auto_gain, noise_suppression, false).device_track_options();
                assert_eq!(options.auto_gain_control, auto_gain);
                // Windows leaves WebRTC NS off so DeepFilterNet runs alone on the hook.
                assert_eq!(
                    options.noise_suppression,
                    noise_suppression && !cfg!(windows)
                );
            }
        }
    }

    #[test]
    fn echo_cancellation_is_on_in_every_combination() {
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                for music_mode in [false, true] {
                    let settings = mic(auto_gain, noise_suppression, music_mode);
                    assert!(settings.apm_config().echo_canceller, "{settings:?}");
                }
            }
        }
    }

    #[test]
    fn music_mode_keeps_only_echo_cancellation_whatever_the_switches() {
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                let settings = mic(auto_gain, noise_suppression, true);
                assert!(!settings.uses_device_track());
                assert!(!settings.ml_noise_suppression());
                assert_eq!(
                    settings.apm_config(),
                    ApmConfig {
                        echo_canceller: true,
                        gain_controller: false,
                        high_pass_filter: false,
                        noise_suppression: false
                    }
                );
            }
        }
    }

    #[test]
    fn noise_modes_round_trip_through_their_keys() {
        for mode in NoiseMode::ALL {
            assert_eq!(NoiseMode::from_key(mode.key()), Some(mode));
        }
        assert_eq!(NoiseMode::from_key("voice"), None);
    }
}
