//! Turns recorded speech into the file a voice message is: AAC in an MP4, as the phone apps send it.

use rusty_aac::{AacEncoder, AacEncoderConfig};

use crate::mp4::{self, FRAME, Sound};

pub const RATE: u32 = 48_000;
/// Enough for a voice, and a minute stays under half a megabyte.
pub const BITS_PER_SECOND: u32 = 56_000;

pub struct VoiceFile {
    encoder: AacEncoder,
    packets: Vec<Vec<u8>>,
    samples: u64,
}

impl VoiceFile {
    pub fn new() -> VoiceFile {
        let mut encoder = AacEncoder::new(AacEncoderConfig {
            bitrate_bps: BITS_PER_SECOND,
            ..AacEncoderConfig::default()
        });
        encoder.set_streaming(true);
        VoiceFile {
            encoder,
            packets: Vec::new(),
            samples: 0,
        }
    }

    /// Mono at [`RATE`].
    pub fn push(&mut self, samples: &[f32]) -> Result<(), String> {
        self.encoder
            .push_pcm(samples, 1, RATE)
            .map_err(|error| error.to_string())?;
        self.samples += samples.len() as u64;
        self.collect();
        Ok(())
    }

    fn collect(&mut self) {
        while let Ok(packet) = self.encoder.next_packet() {
            self.packets.push(packet.data);
        }
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    pub fn sound(mut self) -> Sound {
        self.encoder.finish();
        self.collect();
        Sound {
            packets: self.packets,
            skip: FRAME,
            heard: self.samples.min(u64::from(u32::MAX)) as u32,
        }
    }

    pub fn finish(self) -> Vec<u8> {
        mp4::file(None, Some(&self.sound()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn number(bytes: &[u8]) -> usize {
        u32::from_be_bytes(bytes.try_into().unwrap()) as usize
    }

    #[test]
    fn the_file_names_the_place_of_the_sound() {
        let mut file = VoiceFile::new();
        file.push(&vec![0.1; RATE as usize]).unwrap();
        let file = file.finish();
        let (mut at, mut kinds) = (0, Vec::new());
        while at < file.len() {
            kinds.push(String::from_utf8(file[at + 4..at + 8].to_vec()).unwrap());
            at += number(&file[at..at + 4]);
        }
        assert_eq!((at, kinds.join(" ")), (file.len(), "ftyp moov mdat".into()));
        let find = |kind: &[u8]| file.windows(4).position(|window| window == kind).unwrap();
        let table = find(b"stco");
        assert_eq!(number(&file[table + 12..table + 16]), find(b"mdat") + 4);
    }
}
