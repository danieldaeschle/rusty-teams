//! How full the voices of a call sound, for the call report. Only the shape is kept, no sound.

use std::sync::Mutex;
use std::time::Instant;

use futures_util::StreamExt;
use libwebrtc::audio_stream::native::NativeAudioStream;
use libwebrtc::prelude::RtcAudioTrack;

use crate::audio::{FRAME_SAMPLES, SAMPLE_RATE};
use crate::voice_bands::{RunningBands, VoiceBands};
use crate::wav_dump::ReceivedDump;

/// What goes out, after the microphone's processing.
pub(crate) static SENT: VoiceMeter = VoiceMeter::new();
/// What the other people send, before the speaker.
pub(crate) static RECEIVED: VoiceMeter = VoiceMeter::new();

/// Reads come every two seconds; a late one loses sound instead of growing the buffer.
const MOST_WAITING: usize = SAMPLE_RATE as usize * 5;

pub(crate) struct VoiceMeter {
    waiting: Mutex<Vec<i16>>,
    total: Mutex<Option<RunningBands>>,
}

impl VoiceMeter {
    const fn new() -> VoiceMeter {
        VoiceMeter {
            waiting: Mutex::new(Vec::new()),
            total: Mutex::new(None),
        }
    }

    /// For the audio thread: it never waits, and the math happens in `read`. Only 48 kHz frames,
    /// another rate would shift the bands.
    pub(crate) fn hear(&self, frame: &[i16]) {
        if frame.len() != FRAME_SAMPLES {
            return;
        }
        if let Ok(mut waiting) = self.waiting.try_lock()
            && waiting.len() + frame.len() <= waiting.capacity()
        {
            waiting.extend_from_slice(frame);
        }
    }

    /// A new call starts from nothing. Until then nothing is heard, as there is no buffer.
    pub(crate) fn restart(&self) {
        if let (Ok(mut waiting), Ok(mut total)) = (self.waiting.lock(), self.total.lock()) {
            *waiting = Vec::with_capacity(MOST_WAITING);
            *total = Some(RunningBands::default());
        }
    }

    pub(crate) fn read(&self) -> Option<VoiceBands> {
        let fresh = {
            let mut waiting = self.waiting.lock().ok()?;
            let heard = waiting.to_vec();
            waiting.clear();
            heard
        };
        let mut total = self.total.lock().ok()?;
        let total = total.as_mut()?;
        total.add(&fresh);
        total.bands()
    }
}

/// `-16.0 / -4.5 / ... dB, level -22 dBFS, 99 % below 5400 Hz, 84 s`; empty without speech.
pub(crate) fn text(bands: Option<VoiceBands>) -> String {
    let Some(bands) = bands else {
        return String::new();
    };
    let shares = bands
        .share_db
        .map(|share| format!("{share:.1}"))
        .join(" / ");
    format!(
        "{shares} dB, level {:.0} dBFS, 99 % below {:.0} Hz, {:.0} s",
        bands.speech_dbfs, bands.rolloff_hz, bands.speech_seconds
    )
}

pub(crate) async fn listen(track: RtcAudioTrack) {
    let mut stream = NativeAudioStream::new(track, SAMPLE_RATE as i32, 1);
    let mut dump = ReceivedDump::from_env();
    while let Some(frame) = stream.next().await {
        RECEIVED.hear(&frame.data);
        if let Some(dump) = dump.as_mut() {
            dump.write(&frame.data, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::SineGenerator;

    #[test]
    fn a_meter_sums_a_call_and_a_new_call_starts_from_nothing() {
        let meter = VoiceMeter::new();
        let speak = |frequency: f32, frames: usize| {
            let mut tone = SineGenerator::new(frequency, 0.3);
            for _ in 0..frames {
                meter.hear(&tone.next_frame());
            }
        };
        speak(200., 100);
        assert_eq!(meter.read(), None);

        meter.restart();
        speak(200., 200);
        meter.read().unwrap();
        speak(200., 200);
        let bands = meter.read().unwrap();
        assert!(bands.share_db[1] > -0.5, "{:?}", bands.share_db);
        assert!((3. ..4.5).contains(&bands.speech_seconds), "{bands:?}");
        assert!(text(Some(bands)).contains(" dBFS, 99 % below "));

        meter.restart();
        assert_eq!(text(meter.read()), "");
    }

    #[test]
    fn a_late_read_loses_sound_and_keeps_the_buffer_small() {
        let meter = VoiceMeter::new();
        meter.restart();
        for _ in 0..2_000 {
            meter.hear(&[500; FRAME_SAMPLES]);
        }
        meter.hear(&[500; 160]);
        assert_eq!(meter.waiting.lock().unwrap().len(), MOST_WAITING);
    }
}
