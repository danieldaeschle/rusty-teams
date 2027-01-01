use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::audio::SAMPLE_RATE;

/// Names a directory for the sound of a call, to look for what makes a voice thin or noisy. The
/// files hold what everybody says and are never deleted, so only a developer sets it.
pub const AUDIO_DUMP_ENV: &str = "CALLING_AUDIO_DUMP";
const HEADER_BYTES: u32 = 44;
/// A WAV cannot say that it is longer, about 12 hours.
const MOST_DATA_BYTES: u32 = u32::MAX - HEADER_BYTES;

/// Mono 16-bit WAV writer for checking each mic processing stage; the header gets its sizes on drop.
pub struct WavDump {
    writer: BufWriter<File>,
    data_bytes: u32,
    full: bool,
}

impl WavDump {
    pub fn create(path: &Path) -> std::io::Result<WavDump> {
        let mut writer = BufWriter::new(File::create(path)?);
        writer.write_all(&header(0, SAMPLE_RATE))?;
        Ok(WavDump {
            writer,
            data_bytes: 0,
            full: false,
        })
    }

    pub fn write(&mut self, samples: &[i16]) {
        for sample in samples {
            if self.full || self.data_bytes + 2 > MOST_DATA_BYTES {
                return;
            }
            if self.writer.write_all(&sample.to_le_bytes()).is_err() {
                return;
            }
            self.data_bytes += 2;
        }
    }

    /// Leaves room for silence without writing it. Silence that no longer fits ends the file.
    fn skip(&mut self, samples: usize) {
        let room = MOST_DATA_BYTES - self.data_bytes;
        let Some(bytes) = u32::try_from(samples * 2).ok().filter(|b| *b <= room) else {
            self.full = true;
            return;
        };
        if self.writer.seek(SeekFrom::Current(bytes.into())).is_ok() {
            self.data_bytes += bytes;
        }
    }

    /// Makes the file readable up to here, for a call that the app does not get to end.
    fn save(&mut self) {
        let _ = self
            .finish()
            .and_then(|()| self.writer.seek(SeekFrom::End(0)));
    }

    fn finish(&mut self) -> std::io::Result<()> {
        self.writer.seek(SeekFrom::Start(0))?;
        self.writer
            .write_all(&header(self.data_bytes, SAMPLE_RATE))?;
        self.writer.flush()
    }
}

impl Drop for WavDump {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

pub(crate) fn header(data_bytes: u32, rate: u32) -> Vec<u8> {
    let byte_rate = rate * 2;
    let mut header = Vec::with_capacity(HEADER_BYTES as usize);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(HEADER_BYTES - 8 + data_bytes).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&rate.to_le_bytes());
    header.extend_from_slice(&byte_rate.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    header
}

/// One WAV per stage of the mic chain, written only when `CALLING_AUDIO_DUMP` names a directory.
pub struct StageDumps {
    stages: Vec<WavDump>,
}

impl StageDumps {
    pub const STAGES: [&str; 5] = ["0-far-end", "1-raw", "2-echo-highpass", "3-gain", "4-noise"];

    pub fn from_env() -> Option<StageDumps> {
        let directory = PathBuf::from(std::env::var_os(AUDIO_DUMP_ENV)?);
        StageDumps::create(&directory).ok()
    }

    pub fn create(directory: &Path) -> std::io::Result<StageDumps> {
        std::fs::create_dir_all(directory)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let stages = StageDumps::STAGES
            .iter()
            .map(|stage| WavDump::create(&directory.join(format!("mic-{stamp}-{stage}.wav"))))
            .collect::<std::io::Result<Vec<_>>>()?;
        Ok(StageDumps { stages })
    }

    pub fn write(&mut self, stage_index: usize, samples: &[i16]) {
        if let Some(stage) = self.stages.get_mut(stage_index) {
            stage.write(samples);
        }
    }
}

/// What the other people send, before the speaker, written only when `CALLING_AUDIO_DUMP` names a
/// directory. A new file starts with every track, so also when the call moves to another connection.
pub(crate) struct ReceivedDump {
    wav: WavDump,
    started: Option<Instant>,
    last: Option<Instant>,
    written: usize,
    unsaved: usize,
}

impl ReceivedDump {
    pub(crate) fn from_env() -> Option<ReceivedDump> {
        let directory = PathBuf::from(std::env::var_os(AUDIO_DUMP_ENV)?);
        ReceivedDump::create(&directory).ok()
    }

    fn create(directory: &Path) -> std::io::Result<ReceivedDump> {
        std::fs::create_dir_all(directory)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
        Ok(ReceivedDump {
            wav: WavDump::create(&directory.join(format!("received-{stamp}.wav")))?,
            started: None,
            last: None,
            written: 0,
            unsaved: 0,
        })
    }

    pub(crate) fn write(&mut self, samples: &[i16], arrived: Instant) {
        let started = *self.started.get_or_insert(arrived);
        let last = self.last.replace(arrived).unwrap_or(arrived);
        // Only at a real break. A speaker clock that runs slow would else cut holes into speech.
        if arrived.saturating_duration_since(last) > RECORDING_GAP_TOLERANCE {
            let missing = missing_samples(arrived.saturating_duration_since(started), self.written);
            self.wav.skip(missing);
            self.written += missing;
        }
        self.wav.write(samples);
        self.written += samples.len();
        self.unsaved += samples.len();
        if self.unsaved >= SAMPLE_RATE as usize {
            self.unsaved = 0;
            self.wav.save();
        }
    }
}

/// Above the ten frames `NativeAudioStream` queues, so a late recorder task never counts audio
/// that is still waiting in the queue as missing.
const RECORDING_GAP_TOLERANCE: Duration = Duration::from_millis(200);

/// The remote track delivers nothing while no packets arrive (DTX). Against the wall clock since
/// the first frame, the WAV gets that time as silence and keeps the call's timeline.
pub(crate) fn missing_samples(since_start: Duration, written: usize) -> usize {
    let expected = (since_start.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
    let tolerance = (RECORDING_GAP_TOLERANCE.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize;
    if expected > written + tolerance {
        expected - written
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_is_a_readable_wav_with_the_written_samples() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("dump.wav");
        {
            let mut dump = WavDump::create(&path).unwrap();
            dump.write(&[1, -2, 3]);
        }
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            SAMPLE_RATE
        );
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 6);
        assert_eq!(&bytes[44..], &[1, 0, 254, 255, 3, 0]);
    }

    #[test]
    fn every_stage_gets_its_own_file() {
        let directory = tempfile::tempdir().unwrap();
        let mut dumps = StageDumps::create(directory.path()).unwrap();
        dumps.write(4, &[5]);
        drop(dumps);
        let names: Vec<String> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), StageDumps::STAGES.len());
        assert!(names.iter().any(|name| name.ends_with("4-noise.wav")));
    }

    #[test]
    fn a_late_queue_adds_nothing_and_a_gap_becomes_silence() {
        assert_eq!(missing_samples(Duration::from_millis(150), 0), 0);
        assert_eq!(missing_samples(Duration::from_secs(1), 48_000 - 9_000), 0);
        assert_eq!(missing_samples(Duration::from_secs(3), 48_000), 96_000);
    }

    #[test]
    fn received_sound_keeps_the_time_of_the_call() {
        let directory = tempfile::tempdir().unwrap();
        let mut dump = ReceivedDump::create(directory.path()).unwrap();
        let start = Instant::now();
        dump.write(&[7; 480], start);
        dump.write(&[8; 480], start + Duration::from_millis(10));
        dump.write(&[9; 480], start + Duration::from_secs(2));
        drop(dump);
        let file = std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let name = file.file_name().into_string().unwrap();
        assert!(name.starts_with("received-") && name.ends_with(".wav"));
        let bytes = std::fs::read(file.path()).unwrap();
        let samples: Vec<i16> = bytes[HEADER_BYTES as usize..]
            .chunks_exact(2)
            .map(|sample| i16::from_le_bytes([sample[0], sample[1]]))
            .collect();
        assert_eq!(samples.len(), 2 * SAMPLE_RATE as usize + 480);
        assert_eq!(bytes[..44], header(samples.len() as u32 * 2, SAMPLE_RATE));
        assert_eq!((samples[479], samples[480], samples[960]), (7, 8, 0));
        assert_eq!((samples[95_999], samples[96_000]), (0, 9));
    }

    #[test]
    fn silence_that_does_not_fit_ends_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("long.wav");
        let mut wav = WavDump::create(&path).unwrap();
        wav.write(&[7; 480]);
        wav.skip(MOST_DATA_BYTES as usize / 2);
        wav.write(&[8; 480]);
        drop(wav);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), 44 + 960);
        assert_eq!(bytes[..44], header(960, SAMPLE_RATE));
    }

    #[test]
    fn a_slow_clock_cuts_no_holes_and_a_killed_app_leaves_a_readable_file() {
        let directory = tempfile::tempdir().unwrap();
        let mut dump = ReceivedDump::create(directory.path()).unwrap();
        let start = Instant::now();
        // One percent slow: 300 ms behind after 30 seconds.
        for frame in 0..3000 {
            dump.write(&[5; 480], start + Duration::from_micros(10_100) * frame);
        }
        let file = std::fs::read_dir(directory.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let bytes = std::fs::read(file.path()).unwrap();
        assert_eq!(bytes[..44], header(3000 * 480 * 2, SAMPLE_RATE));
        assert_eq!(bytes.len(), 44 + 3000 * 480 * 2);
        assert!(bytes[44..].chunks_exact(2).all(|sample| sample == [5, 0]));
        drop(dump);
    }
}
