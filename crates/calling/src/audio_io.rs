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
use crate::mic_processing::MicSettings;
use crate::noise_stage::HookCall;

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
    pub listen_only: bool,
    /// The call still has to switch the microphone on (`call::mic_start`).
    pub microphone_pending: bool,
    platform_acquired: bool,
    pub adm_state: String,
    feeder: Option<(JoinHandle<()>, Arc<AtomicBool>)>,
    hook: HookCall,
    device_track_failed: AtomicBool,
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
        mic: MicSettings,
    ) -> Self {
        let hook = HookCall::new(mic);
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
            // The call before may have ended with the speaker muted.
            factory.set_adm_playout_gain(1.0);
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
            // A shared ADM can still point at the parked meeting's explicit speaker.
            if has_output
                && (*output != DeviceChoice::SystemDefault || factory.platform_adm_ref_count() > 1)
            {
                devices::select_output(factory, output);
            }
        }
        if has_input {
            // WebRTC cancels the echo; its own noise suppression and gain control stay off, because
            // the capture hook (`noise_stage`) runs both. Two noise suppressors in a row take the
            // treble and consonants out of speech.
            let track = factory.create_device_audio_track_with_options("microphone", false, false);
            return AudioSetup {
                factory: factory.clone(),
                track,
                listen_only: false,
                microphone_pending: !microphone_in_use,
                platform_acquired,
                adm_state,
                feeder: None,
                hook,
                device_track_failed: AtomicBool::new(false),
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
            listen_only: mode == AudioMode::Platform,
            microphone_pending: false,
            platform_acquired,
            adm_state,
            feeder: Some((task, running)),
            hook,
            device_track_failed: AtomicBool::new(false),
        }
    }

    /// The setup of a call that began without a microphone, now that there is one. The speaker
    /// goes on as it is. `None` while WebRTC sees no microphone.
    pub fn with_new_microphone(&self, mic: MicSettings) -> Option<Self> {
        if !self.listen_only || !self.platform_acquired || self.factory.recording_devices() <= 0 {
            return None;
        }
        // `stop` of the setup before gives its own hold on the devices back.
        if !self.factory.acquire_platform_adm() {
            return None;
        }
        Some(AudioSetup {
            factory: self.factory.clone(),
            track: (self.factory).create_device_audio_track_with_options(
                "microphone",
                false,
                false,
            ),
            listen_only: false,
            microphone_pending: true,
            platform_acquired: true,
            adm_state: self.adm_state.clone(),
            feeder: None,
            hook: HookCall::new(mic),
            device_track_failed: AtomicBool::new(false),
        })
    }

    /// The only place that switches the microphone track on or off. The capture hook has this
    /// call's mic settings before the first frame goes out, and a silent call lets go of it.
    pub fn set_track_enabled(&self, enabled: bool) {
        let sends = enabled && self.uses_devices();
        if sends {
            self.hook.set_sending(true);
        }
        self.track.set_enabled(enabled);
        if !sends {
            self.hook.set_sending(false);
        }
    }

    pub fn set_mic_settings(&self, mic: MicSettings) {
        self.hook.set_mic(mic);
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

    /// WebRTC could not record the microphone. For the rest of the call our own capture does.
    pub(crate) fn set_device_track_failed(&self) {
        self.device_track_failed.store(true, Ordering::SeqCst);
    }

    pub(crate) fn device_track_failed(&self) -> bool {
        self.uses_devices() && self.device_track_failed.load(Ordering::SeqCst)
    }

    pub(crate) fn uses_platform_playout(&self) -> bool {
        self.platform_acquired
    }

    pub async fn stop(self) {
        // Another call may keep the shared device recording, and this call's connection stays open
        // until the leave is through. Nothing more may go out on it.
        self.set_track_enabled(false);
        if let Some((task, running)) = self.feeder {
            running.store(false, Ordering::SeqCst);
            let _ = task.await;
        }
        // A held call next to a consult call goes on with the same devices.
        if self.platform_acquired {
            if self.factory.platform_adm_ref_count() <= 1 {
                self.factory.set_adm_recording_enabled(false);
                self.factory.set_adm_playout_enabled(false);
            }
            self.factory.release_platform_adm();
        }
    }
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
}
