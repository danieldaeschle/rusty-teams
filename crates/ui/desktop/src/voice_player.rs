//! Plays a recording with pause and seek, on the speaker the calls use.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use rodio::Source as _;

/// What is written to the speaker at once, so a pause is heard after this long at most.
const PIECES_PER_SECOND: usize = 10;
const IDLE: Duration = Duration::from_millis(30);
/// No voice message is longer than this.
const LONGEST: Duration = Duration::from_secs(30 * 60);
/// Half an hour of mono sound at 48 kHz, 173 MB: a small file can hold hours of silence.
const MOST_SAMPLES: usize = 30 * 60 * 48_000;
const UNCHANGED: usize = usize::MAX;
const FULL_SCALE: f32 = i16::MAX as f32;

pub struct Recording {
    pub(crate) rate: u32,
    pub(crate) channels: u16,
    samples: Vec<i16>,
}

impl Recording {
    /// `bytes` are the whole file, usually AAC in an MP4.
    pub fn decode(bytes: Vec<u8>) -> Result<Recording, String> {
        let length = bytes.len() as u64;
        let decoder = rodio::Decoder::builder()
            .with_data(Cursor::new(bytes))
            .with_byte_len(length)
            .build()
            .map_err(|error| error.to_string())?;
        let (rate, channels) = (decoder.sample_rate().get(), decoder.channels().get());
        let samples: Vec<i16> = decoder
            .take_duration(LONGEST)
            .take(MOST_SAMPLES)
            .map(|sample| (sample.clamp(-1., 1.) * FULL_SCALE) as i16)
            .collect();
        if samples.is_empty() {
            return Err("the recording is empty".to_owned());
        }
        Ok(Recording {
            rate,
            channels,
            samples,
        })
    }

    fn samples_per_second(&self) -> usize {
        self.rate as usize * usize::from(self.channels)
    }

    pub fn length(&self) -> Duration {
        self.time_at(self.samples.len())
    }

    fn time_at(&self, sample: usize) -> Duration {
        Duration::from_secs_f64(sample as f64 / self.samples_per_second().max(1) as f64)
    }

    /// The start of a frame, so left and right do not swap.
    fn sample_at(&self, time: Duration) -> usize {
        let frame = (time.as_secs_f64() * f64::from(self.rate)) as usize;
        (frame * usize::from(self.channels)).min(self.samples.len())
    }
}

/// Where the samples go: `write` takes about as long as they play.
pub(crate) trait Speaker {
    fn write(&mut self, samples: &[f32]) -> Result<(), String>;
    fn finish(&mut self) {}
}

struct Control {
    paused: AtomicBool,
    stopped: AtomicBool,
    ended: AtomicBool,
    failed: AtomicBool,
    position: AtomicUsize,
    jump: AtomicUsize,
}

/// Stops when it is dropped.
pub struct Playback {
    recording: Arc<Recording>,
    control: Arc<Control>,
}

impl Playback {
    pub fn start(recording: Recording, from: Duration) -> Playback {
        Playback::start_on(recording, from, crate::notify::platform::open_speaker)
    }

    fn start_on(
        recording: Recording,
        from: Duration,
        open: impl FnOnce(&Recording) -> Result<Box<dyn Speaker>, String> + Send + 'static,
    ) -> Playback {
        let recording = Arc::new(recording);
        let control = Arc::new(Control {
            paused: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            position: AtomicUsize::new(recording.sample_at(from)),
            jump: AtomicUsize::new(UNCHANGED),
        });
        let (sound, state) = (recording.clone(), control.clone());
        std::thread::spawn(move || {
            let played = open(&sound).and_then(|mut speaker| run(&sound, &state, &mut *speaker));
            if let Err(error) = played {
                app_base::diagnostics::record(format!("voice message: {error}"));
                state.failed.store(true, Ordering::SeqCst);
            }
            state.ended.store(true, Ordering::SeqCst);
        });
        Playback { recording, control }
    }

    pub fn set_paused(&self, paused: bool) {
        self.control.paused.store(paused, Ordering::SeqCst);
    }

    pub fn paused(&self) -> bool {
        self.control.paused.load(Ordering::SeqCst)
    }

    pub fn seek(&self, to: Duration) {
        let sample = self.recording.sample_at(to);
        self.control.position.store(sample, Ordering::SeqCst);
        self.control.jump.store(sample, Ordering::SeqCst);
    }

    pub fn position(&self) -> Duration {
        self.recording
            .time_at(self.control.position.load(Ordering::SeqCst))
    }

    pub fn length(&self) -> Duration {
        self.recording.length()
    }

    pub fn ended(&self) -> bool {
        self.control.ended.load(Ordering::SeqCst)
    }

    pub fn failed(&self) -> bool {
        self.control.failed.load(Ordering::SeqCst)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.control.stopped.store(true, Ordering::SeqCst);
    }
}

fn run(recording: &Recording, control: &Control, speaker: &mut dyn Speaker) -> Result<(), String> {
    let frames = (recording.rate as usize / PIECES_PER_SECOND).max(1);
    let piece = frames * usize::from(recording.channels);
    let mut at = control.position.load(Ordering::SeqCst);
    loop {
        if control.stopped.load(Ordering::SeqCst) {
            return Ok(());
        }
        let jump = control.jump.swap(UNCHANGED, Ordering::SeqCst);
        if jump != UNCHANGED {
            at = jump;
        }
        if control.paused.load(Ordering::SeqCst) {
            std::thread::sleep(IDLE);
            continue;
        }
        if at >= recording.samples.len() {
            speaker.finish();
            return Ok(());
        }
        let end = (at + piece).min(recording.samples.len());
        let sound: Vec<f32> = recording.samples[at..end]
            .iter()
            .map(|sample| f32::from(*sample) / FULL_SCALE)
            .collect();
        speaker.write(&sound)?;
        at = end;
        if control.jump.load(Ordering::SeqCst) == UNCHANGED {
            control.position.store(at, Ordering::SeqCst);
        }
    }
}

/// For the systems where rodio plays: two pieces wait in its queue, the rest here.
pub(crate) struct RodioSpeaker {
    player: rodio::Player,
    rate: u32,
    channels: u16,
    _sink: rodio::MixerDeviceSink,
}

impl RodioSpeaker {
    pub(crate) fn new(mut sink: rodio::MixerDeviceSink, recording: &Recording) -> RodioSpeaker {
        sink.log_on_drop(false);
        RodioSpeaker {
            player: rodio::Player::connect_new(sink.mixer()),
            rate: recording.rate,
            channels: recording.channels,
            _sink: sink,
        }
    }
}

impl Speaker for RodioSpeaker {
    fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        let channels = self.channels.try_into().map_err(|_| "no channels")?;
        let rate = self.rate.try_into().map_err(|_| "no sample rate")?;
        while self.player.len() >= 2 {
            std::thread::sleep(IDLE / 3);
        }
        self.player
            .append(rodio::buffer::SamplesBuffer::new(channels, rate, samples));
        Ok(())
    }

    fn finish(&mut self) {
        self.player.sleep_until_end();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;

    struct Tape(Arc<Mutex<Vec<f32>>>);

    impl Speaker for Tape {
        fn write(&mut self, samples: &[f32]) -> Result<(), String> {
            self.0.lock().unwrap().extend_from_slice(samples);
            std::thread::sleep(Duration::from_millis(2));
            Ok(())
        }
    }

    fn recording(seconds: usize) -> Recording {
        Recording {
            rate: 1000,
            channels: 2,
            samples: (0..seconds * 2000).map(|at| (at / 2000) as i16).collect(),
        }
    }

    fn wait(what: impl Fn() -> bool) {
        let started = Instant::now();
        while !what() {
            assert!(started.elapsed() < Duration::from_secs(10), "took too long");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn play(seconds: usize, from: Duration) -> (Playback, Arc<Mutex<Vec<f32>>>) {
        let tape = Arc::new(Mutex::new(Vec::new()));
        let heard = tape.clone();
        let playback =
            Playback::start_on(recording(seconds), from, move |_| Ok(Box::new(Tape(tape))));
        (playback, heard)
    }

    #[test]
    fn a_recording_plays_from_where_it_was_left_to_its_end() {
        let (playback, heard) = play(3, Duration::from_secs(1));
        assert_eq!(playback.length(), Duration::from_secs(3));
        wait(|| playback.ended());
        assert!(!playback.failed());
        assert_eq!(playback.position(), Duration::from_secs(3));
        let heard = heard.lock().unwrap();
        assert_eq!((heard[0], heard.len()), (1. / FULL_SCALE, 4000));
    }

    #[test]
    fn pause_holds_the_place_and_a_jump_moves_it() {
        let (playback, heard) = play(60, Duration::ZERO);
        wait(|| playback.position() > Duration::ZERO);
        playback.set_paused(true);
        std::thread::sleep(IDLE * 2);
        let place = playback.position();
        std::thread::sleep(IDLE * 2);
        assert_eq!(playback.position(), place);
        playback.seek(Duration::from_secs(59));
        assert_eq!(playback.position(), Duration::from_secs(59));
        playback.set_paused(false);
        wait(|| playback.ended());
        assert!(heard.lock().unwrap().contains(&(59. / FULL_SCALE)));
    }

    #[test]
    fn a_speaker_that_does_not_open_is_a_failure() {
        let playback =
            Playback::start_on(recording(1), Duration::ZERO, |_| Err("no speaker".into()));
        wait(|| playback.ended());
        assert!(playback.failed());
    }

    /// Teams records how a name is said as WAV, 16 bit mono at 16 kHz.
    #[test]
    fn a_recorded_name_is_read() {
        let samples = [0i16, 1000, -1000, 0].repeat(400);
        let size = samples.len() as u32 * 2;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1u16, 1].map(u16::to_le_bytes).concat());
        wav.extend([16_000u32, 32_000].map(u32::to_le_bytes).concat());
        wav.extend([2u16, 16].map(u16::to_le_bytes).concat());
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        wav.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        let recording = Recording::decode(wav).unwrap();
        assert_eq!((recording.rate, recording.channels), (16_000, 1));
        assert_eq!(recording.length(), Duration::from_millis(100));
    }

    #[test]
    fn what_is_no_recording_is_refused() {
        assert!(Recording::decode(b"<html>sign in</html>".to_vec()).is_err());
    }
}
