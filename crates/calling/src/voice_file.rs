//! Turns recorded speech into the file a voice message is: AAC in an MP4, as the phone apps send it.

use rusty_aac::{AacEncoder, AacEncoderConfig, audio_specific_config_bytes};

pub const RATE: u32 = 48_000;
/// Enough for a voice, and a minute stays under half a megabyte.
const BITS_PER_SECOND: u32 = 56_000;
const FRAME: u32 = 1024;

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

    pub fn finish(mut self) -> Vec<u8> {
        self.encoder.finish();
        self.collect();
        // The encoder starts with one frame of silence, which the file tells players to skip.
        mp4(&self.packets, self.samples.min(u64::from(u32::MAX)) as u32)
    }
}

fn atom(kind: &[u8; 4], body: &[&[u8]]) -> Vec<u8> {
    let length = 8 + body.iter().map(|part| part.len()).sum::<usize>();
    let mut out = Vec::with_capacity(length);
    out.extend((length as u32).to_be_bytes());
    out.extend(kind);
    body.iter().for_each(|part| out.extend(*part));
    out
}

fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

const MATRIX: [u32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000];

fn mp4(packets: &[Vec<u8>], heard: u32) -> Vec<u8> {
    let count = packets.len() as u32;
    let whole = count * FRAME;
    let sizes: Vec<u32> = packets.iter().map(|packet| packet.len() as u32).collect();
    let ftyp = atom(b"ftyp", &[b"M4A ", &words(&[0]), b"M4A mp42isom"]);
    // `moov` comes first so a player can start before it has the whole file. It names the place of
    // the sound behind it, so it is built twice: its length does not depend on the number.
    let head = |sound_at: u32| {
        let config = audio_specific_config_bytes(RATE, 1);
        let entry = atom(
            b"mp4a",
            &[
                &[0, 0, 0, 0, 0, 0, 0, 1],
                &words(&[0, 0]),
                &[0, 1, 0, 16, 0, 0, 0, 0],
                &words(&[RATE << 16]),
                &esds(&config),
            ],
        );
        let table = atom(
            b"stbl",
            &[
                &atom(b"stsd", &[&words(&[0, 1]), &entry]),
                &atom(b"stts", &[&words(&[0, 1, count, FRAME])]),
                &atom(b"stsc", &[&words(&[0, 1, 1, count, 1])]),
                &atom(b"stsz", &[&words(&[0, 0, count]), &words(&sizes)]),
                &atom(b"stco", &[&words(&[0, 1, sound_at])]),
            ],
        );
        let data = atom(b"dref", &[&words(&[0, 1]), &atom(b"url ", &[&words(&[1])])]);
        let media = atom(
            b"minf",
            &[
                &atom(b"smhd", &[&words(&[0, 0])]),
                &atom(b"dinf", &[&data]),
                &table,
            ],
        );
        let mdia = atom(
            b"mdia",
            &[
                // Undetermined language.
                &atom(b"mdhd", &[&words(&[0, 0, 0, RATE, whole, 0x55C4_0000])]),
                &atom(
                    b"hdlr",
                    &[&words(&[0, 0]), b"soun", &words(&[0, 0, 0]), b"Sound\0"],
                ),
                &media,
            ],
        );
        let tkhd = atom(
            b"tkhd",
            &[
                &words(&[7, 0, 0, 1, 0, heard, 0, 0, 0, 0x0100_0000]),
                &words(&MATRIX),
                &words(&[0, 0]),
            ],
        );
        let edit = atom(b"elst", &[&words(&[0, 1, heard, FRAME, 0x1_0000])]);
        let track = atom(b"trak", &[&tkhd, &atom(b"edts", &[&edit]), &mdia]);
        let mvhd = atom(
            b"mvhd",
            &[
                &words(&[0, 0, 0, RATE, heard, 0x1_0000, 0x0100_0000, 0, 0]),
                &words(&MATRIX),
                &words(&[0, 0, 0, 0, 0, 0, 2]),
            ],
        );
        atom(b"moov", &[&mvhd, &track])
    };
    let sound_at = (ftyp.len() + head(0).len() + 8) as u32;
    let mut file = ftyp;
    file.extend(head(sound_at));
    let sound: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
    file.extend(atom(b"mdat", &sound));
    file
}

/// The description of the sound for the decoder. Every length here fits one byte.
fn esds(config: &[u8]) -> Vec<u8> {
    let tagged = |tag: u8, body: &[&[u8]]| {
        let length = body.iter().map(|part| part.len()).sum::<usize>();
        let mut out = vec![tag, length as u8];
        body.iter().for_each(|part| out.extend(*part));
        out
    };
    let decoder = tagged(
        4,
        &[
            &[0x40, 0x15, 0, 0x18, 0],
            &words(&[BITS_PER_SECOND * 2, BITS_PER_SECOND]),
            &tagged(5, &[config]),
        ],
    );
    let stream = tagged(3, &[&[0, 1, 0], &decoder, &tagged(6, &[&[2]])]);
    atom(b"esds", &[&words(&[0]), &stream])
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
