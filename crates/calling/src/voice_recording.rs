//! Records a voice message, or how somebody says their name, from the microphone of the calls,
//! straight into the file that is sent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::devices::DeviceChoice;
use crate::pcm::{Downmix, SampleQueue, i16_to_f32};
use crate::voice_file::{RATE, VoiceFile};
use crate::wav_dump::header;

/// Longer ones are cut here, what was said until then stays.
pub const LONGEST: Duration = Duration::from_secs(10 * 60);
/// Teams stops the recording of a name here.
pub const LONGEST_NAME: Duration = Duration::from_secs(10);
/// Teams keeps a name at 16 kHz.
const NAME_STEP: usize = 3;
const IDLE: Duration = Duration::from_millis(5);
/// A microphone that gives nothing for this long is not there or not allowed.
const SILENT_START: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceClip {
    pub bytes: Vec<u8>,
    pub seconds: u32,
}

/// What the recording becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// AAC in an MP4.
    Message,
    /// WAV, as Teams keeps the names of people.
    Name,
}

enum File {
    Message(VoiceFile),
    Name(Vec<i16>),
}

impl File {
    fn push(&mut self, frame: &[i16]) -> Result<(), String> {
        match self {
            File::Message(file) => file.push(&i16_to_f32(frame)),
            File::Name(samples) => {
                let mean = |part: &[i16]| {
                    let sum: i32 = part.iter().map(|sample| i32::from(*sample)).sum();
                    (sum / part.len() as i32) as i16
                };
                samples.extend(frame.chunks(NAME_STEP).map(mean));
                Ok(())
            }
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            File::Message(file) => file.finish(),
            File::Name(samples) => wav(&samples, RATE / NAME_STEP as u32),
        }
    }
}

fn wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let mut file = header(samples.len() as u32 * 2, rate);
    file.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    file
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    ended: AtomicBool,
    samples: AtomicU64,
}

/// Dropped without [`VoiceRecording::finish`], the microphone stops and nothing is kept.
pub struct VoiceRecording {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<Result<VoiceClip, String>>>,
}

impl VoiceRecording {
    pub fn start(microphone: DeviceChoice, purpose: Purpose) -> VoiceRecording {
        VoiceRecording::run(move |shared| {
            let queue = SampleQueue::default();
            // Kept on this thread: the stream of the microphone must not move.
            let _capture = crate::sound_capture::start_microphone(
                &microphone,
                None,
                queue.clone(),
                Downmix::Speech,
            )
            .map_err(|error| error.to_string())?;
            record(shared, purpose, || queue.next_frame())
        })
    }

    /// Records nothing from anywhere, at the pace of a real one. For the demo.
    pub fn silence(purpose: Purpose) -> VoiceRecording {
        VoiceRecording::run(move |shared| {
            let started = Instant::now();
            let mut given = Duration::ZERO;
            record(shared, purpose, move || {
                (given < started.elapsed()).then(|| {
                    given += Duration::from_millis(10);
                    vec![0; crate::audio::FRAME_SAMPLES]
                })
            })
        })
    }

    fn run(
        work: impl FnOnce(&Shared) -> Result<VoiceClip, String> + Send + 'static,
    ) -> VoiceRecording {
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        let worker = std::thread::spawn(move || {
            let clip = work(&state);
            state.ended.store(true, Ordering::SeqCst);
            clip
        });
        VoiceRecording {
            shared,
            worker: Some(worker),
        }
    }

    pub fn elapsed(&self) -> Duration {
        let samples = self.shared.samples.load(Ordering::SeqCst);
        Duration::from_millis(samples * 1000 / u64::from(RATE))
    }

    /// It ended by itself: the longest time is over or the microphone failed. `finish` tells which.
    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::SeqCst)
    }

    /// Waits a moment for the end of the file, so not for the UI thread.
    pub fn finish(mut self) -> Result<VoiceClip, String> {
        self.shared.stop.store(true, Ordering::SeqCst);
        match self.worker.take().map(JoinHandle::join) {
            Some(Ok(clip)) => clip,
            _ => Err("the recording stopped unexpectedly".to_owned()),
        }
    }
}

impl Drop for VoiceRecording {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}

fn record(
    shared: &Shared,
    purpose: Purpose,
    mut next: impl FnMut() -> Option<Vec<i16>>,
) -> Result<VoiceClip, String> {
    let (mut file, longest) = match purpose {
        Purpose::Message => (File::Message(VoiceFile::new()), LONGEST),
        Purpose::Name => (File::Name(Vec::new()), LONGEST_NAME),
    };
    let mut samples = 0u64;
    let longest = longest.as_secs() * u64::from(RATE);
    let started = Instant::now();
    loop {
        // Read before the stop, so the last word is in it.
        let stop = shared.stop.load(Ordering::SeqCst);
        while let Some(frame) = next() {
            file.push(&frame)?;
            samples += frame.len() as u64;
            shared.samples.store(samples, Ordering::SeqCst);
            if samples >= longest {
                break;
            }
        }
        if stop || samples >= longest {
            break;
        }
        if samples == 0 && started.elapsed() > SILENT_START {
            return Err("the microphone gives no sound".to_owned());
        }
        std::thread::sleep(IDLE);
    }
    if samples == 0 {
        return Err("nothing was recorded".to_owned());
    }
    Ok(VoiceClip {
        bytes: file.finish(),
        // Teams shows a length of zero as nothing.
        seconds: (samples.div_ceil(u64::from(RATE)) as u32).max(1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FRAME_SAMPLES;

    fn speaking(frames: usize) -> VoiceRecording {
        speaking_for(Purpose::Message, frames)
    }

    fn speaking_for(purpose: Purpose, frames: usize) -> VoiceRecording {
        let mut left = frames;
        VoiceRecording::run(move |shared| {
            record(shared, purpose, move || {
                left = left.checked_sub(1)?;
                Some(vec![1000; FRAME_SAMPLES])
            })
        })
    }

    fn wait(what: impl Fn() -> bool) {
        let started = Instant::now();
        while !what() {
            assert!(started.elapsed() < Duration::from_secs(20), "took too long");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_recording_becomes_an_mp4_with_its_length() {
        let recording = speaking(150);
        wait(|| recording.elapsed() == Duration::from_millis(1500));
        assert!(!recording.ended());
        let clip = recording.finish().unwrap();
        assert_eq!((clip.seconds, &clip.bytes[4..8]), (2, &b"ftyp"[..]));
    }

    #[test]
    fn a_stop_before_the_first_sound_sends_nothing() {
        assert!(speaking(0).finish().is_err());
    }

    #[test]
    fn three_samples_of_a_name_become_their_mean() {
        let mut file = File::Name(Vec::new());
        file.push(&[0, 300, 600, -3, -3, -3]).unwrap();
        let samples = [300i16, -3].map(i16::to_le_bytes).concat();
        assert_eq!(file.finish()[44..], samples);
    }

    #[test]
    fn a_name_becomes_a_wav_and_ends_after_ten_seconds() {
        let recording = speaking_for(Purpose::Name, usize::MAX);
        wait(|| recording.ended());
        let clip = recording.finish().unwrap();
        assert_eq!((clip.seconds, &clip.bytes[..4]), (10, &b"RIFF"[..]));
        assert_eq!(clip.bytes.len(), 44 + 10 * 16_000 * 2);
        assert_eq!(clip.bytes[24..28], 16_000u32.to_le_bytes());
        assert_eq!(clip.bytes[44..46], 1000i16.to_le_bytes());
    }

    #[test]
    fn a_very_long_recording_ends_by_itself_and_is_kept() {
        let recording = speaking(usize::MAX);
        wait(|| recording.ended());
        assert_eq!(recording.finish().unwrap().seconds, 600);
    }
}
