use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use libwebrtc::audio_source::native::NativeAudioSource;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use tokio::task::JoinHandle;
use tokio::time::interval;

use crate::audio::{ClipGenerator, FRAME_SAMPLES, SAMPLE_RATE, SineGenerator};
use crate::devices::{self, DeviceChoice};
use crate::mic_processing::{DeviceTrackOptions, MicSettings};

const TONE_AMPLITUDE: f32 = 0.3;
const SOURCE_QUEUE_MS: u32 = 100;
const FRAME_PERIOD: Duration = Duration::from_millis(10);
pub const AUDIO_MODE_ENV: &str = "CALLING_AUDIO";
pub const AUDIO_FILE_ENV: &str = "CALLING_AUDIO_FILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioMode {
    #[default]
    Platform,
    Tone,
    Silence,
    File,
}

impl AudioMode {
    pub fn from_env() -> Self {
        Self::parse(std::env::var(AUDIO_MODE_ENV).ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Self {
        match value.map(str::to_ascii_lowercase).as_deref() {
            Some("tone") => AudioMode::Tone,
            Some("silence") => AudioMode::Silence,
            Some("file") => AudioMode::File,
            _ => AudioMode::Platform,
        }
    }
}

pub struct AudioSetup {
    factory: PeerConnectionFactory,
    pub track: RtcAudioTrack,
    /// One platform device track per distinct set of WebRTC options; the call swaps between
    /// them when the mic switches change.
    device_tracks: Vec<(DeviceTrackOptions, RtcAudioTrack)>,
    pub listen_only: bool,
    /// The call still has to switch the microphone on (`call::mic_start`).
    pub microphone_pending: bool,
    platform_acquired: bool,
    pub adm_state: String,
    feeder: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
}

fn device_count_text(count: Option<i16>) -> String {
    count.map_or_else(|| "n/a".to_owned(), |count| count.to_string())
}

impl AudioSetup {
    pub fn start(
        factory: &PeerConnectionFactory,
        mode: AudioMode,
        tone_hz: f32,
        input: &DeviceChoice,
        output: &DeviceChoice,
    ) -> Self {
        let platform_acquired = mode == AudioMode::Platform && factory.acquire_platform_adm();
        let (recording_devices, playout_devices) = if platform_acquired {
            (
                Some(factory.recording_devices()),
                Some(factory.playout_devices()),
            )
        } else {
            (None, None)
        };
        let has_input = recording_devices.is_some_and(|count| count > 0);
        let has_output = playout_devices.is_some_and(|count| count > 0);
        // Another call (a held one next to a consult call) already records.
        let mut microphone_in_use = has_input
            && factory.platform_adm_ref_count() > 1
            && factory.adm_recording_enabled()
            && factory.recording_is_initialized();
        if platform_acquired && !microphone_in_use {
            // A held call finds it switched off when it resumes, and opens its microphone again.
            factory.set_adm_recording_enabled(false);
        }
        let adm_state = format!(
            "acquired {platform_acquired}, recording devices {}, playout devices {}, adm refs {}",
            device_count_text(recording_devices),
            device_count_text(playout_devices),
            factory.platform_adm_ref_count()
        );
        if platform_acquired {
            factory.set_adm_playout_enabled(has_output);
            // Opening the microphone here would block WebRTC's worker thread, and with it the
            // offer or answer. Only a call that already records (a consult call runs next to it)
            // has the device open, so there it is selected at once.
            if microphone_in_use {
                microphone_in_use = devices::select_input(factory, input);
                if !microphone_in_use {
                    factory.stop_recording();
                    factory.set_adm_recording_enabled(false);
                }
            }
        }
        if has_input {
            // One device track per distinct WebRTC option set from `device_track_option_sets`:
            // four on Linux and macOS, two on Windows. The track for the default settings starts
            // outgoing. WebRTC AGC follows the auto gain switch on every OS. With noise suppression
            // on, Linux and macOS keep WebRTC NS on the track and add the DeepFilterNet capture hook;
            // Windows leaves WebRTC NS off so DeepFilterNet runs alone on 48 kHz mics (with WebRTC NS
            // fallback inside the capture hook for 16 kHz input, warm-up and overload).
            let device_tracks: Vec<(DeviceTrackOptions, RtcAudioTrack)> =
                device_track_option_sets()
                    .into_iter()
                    .map(|options| {
                        let label = format!(
                            "microphone-ns{}-agc{}",
                            u8::from(options.noise_suppression),
                            u8::from(options.auto_gain_control)
                        );
                        let track = factory.create_device_audio_track_with_options(
                            &label,
                            options.noise_suppression,
                            options.auto_gain_control,
                        );
                        (options, track)
                    })
                    .collect();
            let track = device_tracks
                .iter()
                .find(|(options, _)| *options == MicSettings::default().device_track_options())
                .map(|(_, track)| track.clone())
                .expect("the default options are in the set");
            // After the voice engine exists. Selecting the speakers before that
            // is undone by its init, which then opens them a second time.
            if has_output && *output != DeviceChoice::SystemDefault {
                devices::select_output(factory, output);
            }
            return AudioSetup {
                factory: factory.clone(),
                track,
                device_tracks,
                listen_only: false,
                microphone_pending: !microphone_in_use,
                platform_acquired,
                adm_state,
                feeder: None,
            };
        }
        let generator = match mode {
            AudioMode::File => std::env::var_os(AUDIO_FILE_ENV)
                .and_then(|path| std::fs::read(path).ok())
                .and_then(|bytes| ClipGenerator::from_wav(&bytes))
                .map_or(
                    FrameGenerator::Sine(SineGenerator::new(tone_hz, 0.0)),
                    FrameGenerator::Clip,
                ),
            AudioMode::Tone => FrameGenerator::Sine(SineGenerator::new(tone_hz, TONE_AMPLITUDE)),
            AudioMode::Platform | AudioMode::Silence => {
                FrameGenerator::Sine(SineGenerator::new(tone_hz, 0.0))
            }
        };
        let source = NativeAudioSource::new(
            AudioSourceOptions::default(),
            SAMPLE_RATE,
            1,
            SOURCE_QUEUE_MS,
        );
        let track = factory.create_audio_track("microphone", source.clone());
        let running = Arc::new(AtomicBool::new(true));
        let task = tokio::spawn(feed_frames(source, generator, running.clone()));
        AudioSetup {
            factory: factory.clone(),
            track,
            device_tracks: Vec::new(),
            listen_only: mode == AudioMode::Platform,
            microphone_pending: false,
            platform_acquired,
            adm_state,
            feeder: Some((task, running)),
        }
    }

    pub fn device_track(&self, settings: MicSettings) -> &RtcAudioTrack {
        let wanted = settings.device_track_options();
        self.device_tracks
            .iter()
            .find(|(options, _)| *options == wanted)
            .map_or(&self.track, |(_, track)| track)
    }

    pub fn set_device_tracks_enabled(&self, enabled: bool) {
        self.track.set_enabled(enabled);
        for (_, track) in &self.device_tracks {
            track.set_enabled(enabled);
        }
    }

    /// Opens the speaker before the answer arrives, so applying the answer does not wait for it.
    pub fn open_playout(&self) {
        if self.platform_acquired
            && self.factory.adm_playout_enabled()
            && !self.factory.playout_is_initialized()
        {
            let _ = self.factory.init_playout() && self.factory.start_playout();
        }
    }

    pub fn uses_devices(&self) -> bool {
        self.platform_acquired && self.feeder.is_none()
    }

    pub async fn stop(self) {
        // Another call may keep the shared device recording, and this call's connection stays open
        // until the leave is through. Nothing more may go out on it.
        self.set_device_tracks_enabled(false);
        if let Some((task, running)) = self.feeder {
            running.store(false, Ordering::SeqCst);
            let _ = task.await;
        }
        if self.platform_acquired {
            // A held call next to a consult call goes on with the same devices.
            if self.factory.platform_adm_ref_count() <= 1 {
                self.factory.set_adm_recording_enabled(false);
                self.factory.set_adm_playout_enabled(false);
            }
            self.factory.release_platform_adm();
        }
    }
}

/// Every option set the mic switches can ask for, without duplicates (Windows has two).
pub(crate) fn device_track_option_sets() -> Vec<DeviceTrackOptions> {
    let mut sets = Vec::new();
    for noise_suppression in [true, false] {
        for auto_gain in [true, false] {
            let options = MicSettings {
                noise_suppression,
                auto_gain,
                ..MicSettings::default()
            }
            .device_track_options();
            if !sets.contains(&options) {
                sets.push(options);
            }
        }
    }
    sets
}

enum FrameGenerator {
    Sine(SineGenerator),
    Clip(ClipGenerator),
}

impl FrameGenerator {
    fn next_frame(&mut self) -> Vec<i16> {
        match self {
            FrameGenerator::Sine(generator) => generator.next_frame(),
            FrameGenerator::Clip(generator) => generator.next_frame(),
        }
    }
}

async fn feed_frames(
    source: NativeAudioSource,
    mut generator: FrameGenerator,
    running: Arc<AtomicBool>,
) {
    let mut tick = interval(FRAME_PERIOD);
    while running.load(Ordering::SeqCst) {
        tick.tick().await;
        let frame = AudioFrame {
            data: generator.next_frame().into(),
            sample_rate: SAMPLE_RATE,
            num_channels: 1,
            samples_per_channel: FRAME_SAMPLES as u32,
        };
        if source.capture_frame(&frame).await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_mode_parses_the_environment_value() {
        assert_eq!(AudioMode::parse(None), AudioMode::Platform);
        assert_eq!(AudioMode::parse(Some("tone")), AudioMode::Tone);
        assert_eq!(AudioMode::parse(Some("SILENCE")), AudioMode::Silence);
        assert_eq!(AudioMode::parse(Some("file")), AudioMode::File);
        assert_eq!(AudioMode::parse(Some("whatever")), AudioMode::Platform);
    }

    #[test]
    fn one_device_track_exists_per_distinct_option_set() {
        let options = device_track_option_sets();
        let expected = if cfg!(windows) { 2 } else { 4 };
        assert_eq!(options.len(), expected);
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                let settings = MicSettings {
                    auto_gain,
                    noise_suppression,
                    ..MicSettings::default()
                };
                assert!(options.contains(&settings.device_track_options()));
            }
        }
    }
}
