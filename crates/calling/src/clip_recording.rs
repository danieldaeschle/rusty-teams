//! Records a video clip from the camera, a screen or a window, with the microphone, for a message.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;
use libwebrtc::video_frame::{I420Buffer, VideoBuffer};
use webrtc_sys::clip_encoder::ffi::{ClipEncoder, new_clip_encoder};

use crate::capture::Capture;
use crate::devices::DeviceChoice;
use crate::error::{Error, Result};
use crate::mp4::{self, FRAME, Picture, Pictures, Sound};
use crate::pcm::{Downmix, SampleQueue, i16_to_f32};
use crate::screen::{ShareSource, start_screen_capture};
use crate::video_frame::{FrameGate, bgra_from_i420, fit_width};
use crate::video_pattern::{PatternKind, pattern_frame};
use crate::voice_file::{RATE, VoiceFile};

/// Teams ends a clip here.
pub const LONGEST: Duration = Duration::from_secs(60);
const FPS: u32 = 30;
const KILOBITS: u32 = 2500;
const LONG_SIDE: u32 = 1280;
const SHORT_SIDE: u32 = 720;
/// A trimmed clip can start this often.
const KEY_EVERY_MS: u32 = 500;
/// A source where nothing moves sends no pictures. After this long its last one counts again.
const STILL_SOURCE: Duration = Duration::from_millis(500);
const STILL_CHECK: Duration = Duration::from_millis(100);
const STILL_WIDTH: u32 = 640;
const STILL_QUALITY: u8 = 80;
const IDLE: Duration = Duration::from_millis(5);
/// Of a hardware encoder that hands its last pictures over later.
const LAST_PICTURES: Duration = Duration::from_secs(1);
/// The sound falls behind this much before silence fills the gap, in samples.
const GAP: u64 = RATE as u64 * 3 / 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipSource {
    Shown(ShareSource),
    /// For the demo: no camera and no microphone.
    Pattern,
}

/// What was recorded. [`RawClip::cut`] makes the file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RawClip {
    pictures: Pictures,
    sound: Option<Sound>,
    stills: Vec<Still>,
    /// The microphone was wanted and gave nothing.
    pub microphone_failed: bool,
}

/// One for every place a cut can start at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Still {
    pub at: Duration,
    pub jpeg: Arc<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipFile {
    pub bytes: Vec<u8>,
    /// The first picture, as a JPEG.
    pub thumbnail: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub length: Duration,
}

struct Pending {
    encoder: cxx::UniquePtr<ClipEncoder>,
    started: Instant,
    gate: FrameGate,
    size: (u32, u32),
    sent: usize,
    last_at: Option<Instant>,
    next_key_ms: u32,
    raw: Pictures,
    stills: Vec<Still>,
    failed: Option<String>,
}

#[derive(Default)]
struct Shared {
    recording: Mutex<Option<Pending>>,
    /// In the size of a clip, also while nothing is recorded yet.
    last: Mutex<Option<I420Buffer>>,
}

impl Shared {
    fn deliver(&self, frame: &I420Buffer) {
        let (width, height) = clip_size(frame.width(), frame.height());
        let frame = frame.scale(width as i32, height as i32);
        if let Ok(mut recording) = self.recording.lock()
            && let Some(pending) = recording.as_mut()
        {
            pending.add(&frame, Instant::now());
        }
        if let Ok(mut last) = self.last.lock() {
            *last = Some(frame);
        }
    }

    /// `false` when the recording is over.
    fn repeat_still(&self) -> bool {
        let Ok(mut recording) = self.recording.lock() else {
            return false;
        };
        let Some(pending) = recording.as_mut() else {
            return false;
        };
        let now = Instant::now();
        let still = (pending.last_at)
            .is_none_or(|last| now.saturating_duration_since(last) >= STILL_SOURCE);
        if still
            && let Ok(last) = self.last.lock()
            && let Some(frame) = last.as_ref()
        {
            pending.add(frame, now);
        }
        true
    }
}

/// Opens the source at once, so that a preview runs before the recording starts.
pub struct ClipRecorder {
    shared: Arc<Shared>,
    sound: Option<SoundTrack>,
    started: Option<Instant>,
    _capture: Capture,
}

struct SoundTrack {
    stop: Arc<AtomicBool>,
    worker: JoinHandle<Option<Sound>>,
}

impl Drop for ClipRecorder {
    fn drop(&mut self) {
        if let Some(sound) = &self.sound {
            sound.stop.store(true, Ordering::SeqCst);
        }
    }
}

impl ClipRecorder {
    /// `show` gets every picture, `ended` runs once when the source stops by itself.
    pub fn open(
        source: ClipSource,
        mut show: impl FnMut(I420Buffer) + Send + 'static,
        ended: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Result<ClipRecorder> {
        let shared = Arc::new(Shared::default());
        let state = shared.clone();
        let deliver = move |frame: I420Buffer| {
            state.deliver(&frame);
            show(frame);
        };
        let capture = match source {
            ClipSource::Shown(source) => {
                start_screen_capture(source, Arc::new(AtomicU32::new(FPS)), deliver, ended)?
            }
            ClipSource::Pattern => pattern(deliver)?,
        };
        Ok(ClipRecorder {
            shared,
            sound: None,
            started: None,
            _capture: capture,
        })
    }

    /// Without a microphone the clip has no sound.
    pub fn record(&mut self, microphone: Option<DeviceChoice>) {
        let started = Instant::now();
        self.started = Some(started);
        self.sound = microphone.map(|microphone| SoundTrack::start(microphone, started));
        if let Ok(mut recording) = self.shared.recording.lock() {
            *recording = Some(Pending::new(started));
        }
        self.shared.repeat_still();
        let shared = Arc::downgrade(&self.shared);
        std::thread::spawn(move || {
            while shared.upgrade().is_some_and(|shared| shared.repeat_still()) {
                std::thread::sleep(STILL_CHECK);
            }
        });
    }

    pub fn elapsed(&self) -> Option<Duration> {
        self.started.map(|started| started.elapsed().min(LONGEST))
    }

    /// The encoder refused the pictures.
    pub fn failure(&self) -> Option<String> {
        let recording = self.shared.recording.lock().ok()?;
        recording.as_ref()?.failed.clone()
    }

    /// Waits a moment for the last pictures and the sound, so not for the UI thread.
    pub fn finish(mut self) -> std::result::Result<RawClip, String> {
        let pending = (self.shared.recording.lock().ok())
            .and_then(|mut recording| recording.take())
            .ok_or("nothing was recorded")?;
        let wanted_sound = self.sound.is_some();
        let sound = self.sound.take().and_then(SoundTrack::finish);
        let (pictures, stills) = pending.finish()?;
        Ok(RawClip {
            microphone_failed: wanted_sound && sound.is_none(),
            pictures,
            sound,
            stills,
        })
    }
}

fn pattern(mut deliver: impl FnMut(I420Buffer) + Send + 'static) -> Result<Capture> {
    Capture::spawn_thread("clip-pattern", move |stop| {
        let mut tick = 0;
        while !stop.load(Ordering::SeqCst) {
            deliver(pattern_frame(PatternKind::Camera, tick));
            tick = tick.wrapping_add(1);
            std::thread::sleep(Duration::from_secs(1) / FPS);
        }
    })
    .map_err(|error| Error::Webrtc(format!("pattern thread: {error}")))
}

fn clip_size(width: u32, height: u32) -> (u32, u32) {
    let (most_wide, most_high) = match width >= height {
        true => (LONG_SIDE, SHORT_SIDE),
        false => (SHORT_SIDE, LONG_SIDE),
    };
    let scale = (f64::from(most_wide) / f64::from(width.max(1)))
        .min(f64::from(most_high) / f64::from(height.max(1)))
        .min(1.);
    let side = |length: u32| ((f64::from(length) * scale) as u32 & !1).max(2);
    (side(width), side(height))
}

impl Pending {
    fn new(started: Instant) -> Pending {
        Pending {
            encoder: cxx::UniquePtr::null(),
            started,
            gate: FrameGate::new(FPS),
            size: (0, 0),
            sent: 0,
            last_at: None,
            next_key_ms: 0,
            raw: Pictures::default(),
            stills: Vec::new(),
            failed: None,
        }
    }

    fn add(&mut self, frame: &I420Buffer, now: Instant) {
        let at = now.saturating_duration_since(self.started);
        if self.failed.is_some() || at >= LONGEST || !self.gate.admit(now) {
            return;
        }
        self.last_at = Some(now);
        if self.encoder.is_null() {
            // A window can change its size, a video cannot: later pictures are scaled to this one.
            self.size = clip_size(frame.width(), frame.height());
            self.encoder = new_clip_encoder(self.size.0, self.size.1, FPS, KILOBITS);
        }
        let Some(encoder) = self.encoder.as_mut() else {
            self.failed = Some("no video encoder on this computer".to_owned());
            return;
        };
        let (width, height) = self.size;
        let scaled = ((frame.width(), frame.height()) != self.size)
            .then(|| frame.scale(width as i32, height as i32));
        let frame = scaled.as_ref().unwrap_or(frame);
        let ((y, u, v), (stride_y, stride_u, _)) = (frame.data(), frame.strides());
        let at_ms = at.as_millis() as u32;
        let key = at_ms >= self.next_key_ms;
        if key {
            self.next_key_ms = at_ms + KEY_EVERY_MS;
            self.stills.extend(still(frame, at));
        }
        if encoder.encode(y, u, v, stride_y, stride_u, width, height, at_ms, key) {
            self.sent += 1;
        } else {
            self.failed = Some("the video encoder refused a picture".to_owned());
        }
        self.collect();
    }

    fn collect(&mut self) {
        let Some(encoder) = self.encoder.as_mut() else {
            return;
        };
        for frame in encoder.take() {
            let mut data = Vec::with_capacity(frame.data.len() + 8);
            for part in parts(&frame.data) {
                match part[0] & 0x1F {
                    7 => self.raw.sequence = part.to_vec(),
                    8 => self.raw.picture = part.to_vec(),
                    // A mark between pictures, which an MP4 does not have.
                    9 => {}
                    _ => {
                        data.extend((part.len() as u32).to_be_bytes());
                        data.extend(part);
                    }
                }
            }
            self.raw.list.push(Picture {
                at_ms: frame.time_ms,
                key: frame.key,
                data,
            });
        }
    }

    fn finish(mut self) -> std::result::Result<(Pictures, Vec<Still>), String> {
        let length = self.started.elapsed().min(LONGEST);
        let waited = Instant::now();
        self.collect();
        while self.raw.list.len() < self.sent && waited.elapsed() < LAST_PICTURES {
            std::thread::sleep(IDLE);
            self.collect();
        }
        if let Some(failed) = self.failed {
            return Err(failed);
        }
        if !self.raw.list.first().is_some_and(|picture| picture.key) {
            return Err("the source gave no picture".to_owned());
        }
        // The first picture stands from the start, so that picture and sound begin together.
        self.raw.list[0].at_ms = 0;
        (self.raw.width, self.raw.height) = self.size;
        self.raw.length_ms = length.as_millis() as u32;
        Ok((self.raw, self.stills))
    }
}

fn still(frame: &I420Buffer, at: Duration) -> Option<Still> {
    let (width, height) = fit_width(frame.width(), frame.height(), STILL_WIDTH);
    let picture = bgra_from_i420(frame.scale(width as i32, height as i32));
    let rgb: Vec<u8> = (picture.bgra.chunks_exact(4))
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
        .collect();
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, STILL_QUALITY)
        .encode(&rgb, picture.width, picture.height, ExtendedColorType::Rgb8)
        .ok()?;
    Some(Still {
        at,
        jpeg: Arc::new(jpeg),
    })
}

/// The parts of a picture, without the marks between them.
fn parts(data: &[u8]) -> Vec<&[u8]> {
    let mut marks = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at..at + 3] == [0, 0, 1] {
            marks.push(at);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends = marks.iter().skip(1).copied().chain([data.len()]);
    marks
        .iter()
        .zip(ends)
        .filter_map(|(start, end)| {
            let part = &data[start + 3..end];
            // Zeros behind a part belong to the longer mark of the next one.
            let zeros = part.iter().rev().take_while(|byte| **byte == 0).count();
            (part.len() > zeros).then(|| &part[..part.len() - zeros])
        })
        .collect()
}

impl SoundTrack {
    fn start(microphone: DeviceChoice, started: Instant) -> SoundTrack {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = std::thread::spawn(move || {
            let queue = SampleQueue::default();
            // Kept on this thread: the stream of the microphone must not move.
            let _capture = crate::sound_capture::start_microphone(
                &microphone,
                None,
                queue.clone(),
                Downmix::Speech,
            )
            .ok()?;
            record_sound(&stopped, started, || queue.next_frame())
        });
        SoundTrack { stop, worker }
    }

    fn finish(self) -> Option<Sound> {
        self.stop.store(true, Ordering::SeqCst);
        self.worker.join().ok()?
    }
}

/// `None` when the microphone gave nothing. A gap becomes silence, so the sound stays with the
/// pictures.
fn record_sound(
    stop: &AtomicBool,
    started: Instant,
    mut next: impl FnMut() -> Option<Vec<i16>>,
) -> Option<Sound> {
    let mut file = VoiceFile::new();
    let mut heard = false;
    let longest = LONGEST.as_secs() * u64::from(RATE);
    loop {
        let stopped = stop.load(Ordering::SeqCst);
        let due = (started.elapsed().as_millis() as u64 * u64::from(RATE) / 1000).min(longest);
        let missing = due.saturating_sub(file.samples());
        if missing > GAP {
            file.push(&vec![0.; missing as usize]).ok()?;
        }
        while let Some(frame) = next() {
            heard = true;
            if file.samples() < longest {
                file.push(&i16_to_f32(&frame)).ok()?;
            }
        }
        if stopped || file.samples() >= longest {
            break;
        }
        std::thread::sleep(IDLE);
    }
    heard.then(|| file.sound())
}

impl RawClip {
    pub fn length(&self) -> Duration {
        Duration::from_millis(u64::from(self.pictures.length_ms))
    }

    pub fn stills(&self) -> &[Still] {
        &self.stills
    }

    /// The file of the part from `start` to `end`. It starts at the picture before `start` that a
    /// player can start with, half a second earlier at most.
    pub fn cut(&self, start: Duration, end: Duration) -> ClipFile {
        let all = &self.pictures;
        let start = start.as_millis() as u32;
        let first = (all.list.iter())
            .rposition(|picture| picture.key && picture.at_ms <= start)
            .unwrap_or(0);
        let start = all.list.get(first).map_or(0, |picture| picture.at_ms);
        let end = (end.as_millis() as u32).clamp(start + 1, all.length_ms.max(start + 1));
        let pictures = Pictures {
            list: (all.list.iter().skip(first))
                .take_while(|picture| picture.at_ms < end)
                .map(|picture| Picture {
                    at_ms: picture.at_ms - start,
                    ..picture.clone()
                })
                .collect(),
            length_ms: end - start,
            sequence: all.sequence.clone(),
            picture: all.picture.clone(),
            ..*all
        };
        let sound = self
            .sound
            .as_ref()
            .map(|sound| cut_sound(sound, start, end));
        ClipFile {
            bytes: mp4::file(Some(&pictures), sound.as_ref()),
            thumbnail: (self.stills.iter())
                .rfind(|still| still.at.as_millis() as u32 <= start)
                .or(self.stills.first())
                .map(|still| still.jpeg.clone())
                .unwrap_or_default(),
            width: all.width,
            height: all.height,
            length: Duration::from_millis(u64::from(end - start)),
        }
    }
}

fn cut_sound(sound: &Sound, start_ms: u32, end_ms: u32) -> Sound {
    let at = |milliseconds: u32| milliseconds * (RATE / 1000);
    let start = at(start_ms).min(sound.heard);
    let end = at(end_ms).min(sound.heard);
    // One packet before the first that is heard stays: the decoder needs it.
    let first = (start / FRAME) as usize;
    let last = ((end + FRAME).div_ceil(FRAME) as usize + 1).min(sound.packets.len());
    Sound {
        packets: sound.packets[first.min(last)..last].to_vec(),
        skip: FRAME + start % FRAME,
        heard: end - start,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(at_ms: u32, key: bool) -> Picture {
        Picture {
            at_ms,
            key,
            data: vec![at_ms as u8; 4],
        }
    }

    fn raw() -> RawClip {
        RawClip {
            pictures: Pictures {
                width: 640,
                height: 360,
                sequence: vec![0x67, 0x42, 0xC0, 0x1F],
                picture: vec![0x68, 1],
                list: [0, 250, 500, 750, 1000, 1250]
                    .map(|at_ms| picture(at_ms, at_ms % 500 == 0))
                    .to_vec(),
                length_ms: 1500,
            },
            sound: Some(Sound {
                packets: (0..73).map(|number| vec![number]).collect(),
                skip: FRAME,
                heard: 72_000,
            }),
            stills: Vec::new(),
            microphone_failed: false,
        }
    }

    #[test]
    fn the_parts_of_a_picture_are_found_behind_short_and_long_marks() {
        let data = [
            0, 0, 0, 1, 0x67, 5, 0, 0, 1, 0x68, 6, 0, 0, 0, 1, 0x65, 7, 8,
        ];
        assert_eq!(parts(&data), [&[0x67, 5][..], &[0x68, 6], &[0x65, 7, 8]]);
    }

    #[test]
    fn a_large_picture_is_made_smaller_and_a_small_one_stays() {
        assert_eq!(clip_size(1920, 1080), (1280, 720));
        assert_eq!(clip_size(2560, 1600), (1152, 720));
        assert_eq!(clip_size(1080, 1920), (720, 1280));
        assert_eq!(clip_size(641, 361), (640, 360));
    }

    #[test]
    fn a_cut_starts_with_a_picture_a_player_can_start_with() {
        let clip = raw().cut(Duration::from_millis(800), Duration::from_millis(1100));
        assert_eq!(clip.length, Duration::from_millis(600));
        let sound = cut_sound(raw().sound.as_ref().unwrap(), 500, 1100);
        assert_eq!((sound.heard, sound.skip), (28_800, FRAME + 24_000 % FRAME));
        assert_eq!(sound.packets[0], [23]);
    }

    #[test]
    fn a_recorded_clip_is_a_file_with_pictures() {
        let (shown, pictures) = std::sync::mpsc::channel();
        let show = move |_| drop(shown.send(()));
        let mut recorder = ClipRecorder::open(ClipSource::Pattern, show, |_| {}).unwrap();
        // A new source waits until the ones of other tests have closed.
        pictures.recv_timeout(Duration::from_secs(60)).unwrap();
        recorder.record(None);
        std::thread::sleep(Duration::from_millis(1300));
        assert_eq!(recorder.failure(), None);
        let raw = recorder.finish().unwrap();
        assert!(raw.pictures.list.len() > 10, "{}", raw.pictures.list.len());
        assert!(raw.pictures.list.iter().filter(|one| one.key).count() >= 2);
        let clip = raw.cut(Duration::ZERO, raw.length());
        assert_eq!(&clip.bytes[4..8], b"ftyp");
        assert_eq!(&clip.thumbnail[..2], [0xFF, 0xD8]);
        if let Ok(path) = std::env::var("CLIP_OUT") {
            std::fs::write(path, &clip.bytes).unwrap();
        }
    }

    #[test]
    fn a_source_where_nothing_moves_still_fills_the_clip() {
        let shared = Shared::default();
        shared.deliver(&pattern_frame(PatternKind::Camera, 0));
        let started = Instant::now();
        *shared.recording.lock().unwrap() = Some(Pending::new(started));
        while started.elapsed() < Duration::from_millis(1300) {
            assert!(shared.repeat_still());
            std::thread::sleep(Duration::from_millis(20));
        }
        let pending = shared.recording.lock().unwrap().take().unwrap();
        assert!(!shared.repeat_still());
        let (pictures, stills) = pending.finish().unwrap();
        assert_eq!((pictures.list.len(), stills.len()), (3, 3));
        assert!(pictures.list.iter().all(|picture| picture.key));
    }

    #[test]
    fn a_silent_microphone_is_told_and_a_late_one_stays_with_the_pictures() {
        let stop = AtomicBool::new(true);
        let earlier = Instant::now() - Duration::from_secs(2);
        assert_eq!(record_sound(&stop, earlier, || None), None);
        let mut frames = 1;
        let sound = record_sound(&stop, earlier, || {
            frames -= 1;
            (frames == 0).then(|| vec![900; 480])
        });
        assert!(sound.unwrap().heard >= 96_000);
    }
}
