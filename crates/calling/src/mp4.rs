//! Writes the MP4 files of voice messages and video clips: AAC sound, H.264 pictures, or both.

use rusty_aac::audio_specific_config_bytes;

use crate::voice_file::{BITS_PER_SECOND, RATE};

/// Samples in one packet of sound.
pub const FRAME: u32 = 1024;
/// Of the pictures. The rest of the file counts in samples of the sound.
const MILLISECONDS: u32 = 1000;
const MATRIX: [u32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sound {
    pub packets: Vec<Vec<u8>>,
    /// Samples at the start that players leave out: the encoder begins with one packet of silence.
    pub skip: u32,
    /// Samples a player plays.
    pub heard: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// From the start of the clip.
    pub at_ms: u32,
    /// A player can start here.
    pub key: bool,
    /// The parts of the picture, each with its length before it.
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pictures {
    pub width: u32,
    pub height: u32,
    /// What the decoder needs before the first picture.
    pub sequence: Vec<u8>,
    pub picture: Vec<u8>,
    pub list: Vec<Picture>,
    /// Until when the last picture is shown.
    pub length_ms: u32,
}

impl Pictures {
    fn durations(&self) -> Vec<u32> {
        let ends = (self.list.iter().skip(1).map(|picture| picture.at_ms))
            .chain(std::iter::once(self.length_ms));
        self.list
            .iter()
            .zip(ends)
            .map(|(picture, end)| end.saturating_sub(picture.at_ms).max(1))
            .collect()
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

pub fn file(pictures: Option<&Pictures>, sound: Option<&Sound>) -> Vec<u8> {
    let ftyp = match pictures {
        Some(_) => atom(b"ftyp", &[b"mp42", &words(&[0]), b"mp42isomavc1"]),
        None => atom(b"ftyp", &[b"M4A ", &words(&[0]), b"M4A mp42isom"]),
    };
    let shown = pictures.map_or(0, |pictures| in_samples(pictures.length_ms));
    let heard = sound.map_or(0, |sound| sound.heard);
    let picture_bytes: usize = (pictures.iter())
        .flat_map(|pictures| &pictures.list)
        .map(|picture| picture.data.len())
        .sum();
    // `moov` comes first so a player can start before it has the whole file. It names the places
    // of the data behind it, so it is built twice: its length does not depend on the numbers.
    let head = |data_at: u32| {
        let mvhd = atom(
            b"mvhd",
            &[
                &words(&[0, 0, 0, RATE, shown.max(heard), 0x1_0000, 0x0100_0000, 0, 0]),
                &words(&MATRIX),
                &words(&[0, 0, 0, 0, 0, 0, 3]),
            ],
        );
        let pictures = pictures.map(|pictures| picture_track(pictures, shown, data_at));
        let sound_at = data_at + picture_bytes as u32;
        let sound = sound.map(|sound| sound_track(sound, sound_at));
        atom(
            b"moov",
            &[
                &mvhd,
                &pictures.unwrap_or_default(),
                &sound.unwrap_or_default(),
            ],
        )
    };
    let data_at = (ftyp.len() + head(0).len() + 8) as u32;
    let mut file = ftyp;
    file.extend(head(data_at));
    let data: Vec<&[u8]> = (pictures.iter())
        .flat_map(|pictures| pictures.list.iter().map(|picture| picture.data.as_slice()))
        .chain(
            sound
                .iter()
                .flat_map(|sound| sound.packets.iter().map(Vec::as_slice)),
        )
        .collect();
    file.extend(atom(b"mdat", &data));
    file
}

fn in_samples(milliseconds: u32) -> u32 {
    (u64::from(milliseconds) * u64::from(RATE) / 1000) as u32
}

fn track_head(number: u32, length: u32, volume: u32, size: (u32, u32)) -> Vec<u8> {
    atom(
        b"tkhd",
        &[
            &words(&[7, 0, 0, number, 0, length, 0, 0, 0, volume]),
            &words(&MATRIX),
            &words(&[size.0 << 16, size.1 << 16]),
        ],
    )
}

fn media(scale: u32, length: u32, kind: &[u8; 4], name: &[u8], info: &[u8]) -> Vec<u8> {
    atom(
        b"mdia",
        &[
            // Undetermined language.
            &atom(b"mdhd", &[&words(&[0, 0, 0, scale, length, 0x55C4_0000])]),
            &atom(b"hdlr", &[&words(&[0, 0]), kind, &words(&[0, 0, 0]), name]),
            info,
        ],
    )
}

fn data_in_this_file() -> Vec<u8> {
    let data = atom(b"dref", &[&words(&[0, 1]), &atom(b"url ", &[&words(&[1])])]);
    atom(b"dinf", &[&data])
}

fn picture_track(pictures: &Pictures, shown: u32, data_at: u32) -> Vec<u8> {
    let count = pictures.list.len() as u32;
    let sizes: Vec<u32> = (pictures.list.iter())
        .map(|picture| picture.data.len() as u32)
        .collect();
    let durations: Vec<u32> = (pictures.durations().into_iter())
        .flat_map(|duration| [1, duration])
        .collect();
    let keys: Vec<u32> = (1..)
        .zip(&pictures.list)
        .filter(|(_, picture)| picture.key)
        .map(|(number, _)| number)
        .collect();
    let (width, height) = (pictures.width as u16, pictures.height as u16);
    let entry = atom(
        b"avc1",
        &[
            &[0, 0, 0, 0, 0, 0, 0, 1],
            &[0; 16],
            &width.to_be_bytes(),
            &height.to_be_bytes(),
            // 72 dpi, one picture per sample.
            &words(&[0x0048_0000, 0x0048_0000, 0]),
            &[0, 1],
            &[0; 32],
            &[0, 0x18, 0xFF, 0xFF],
            &decoder(pictures),
        ],
    );
    let table = atom(
        b"stbl",
        &[
            &atom(b"stsd", &[&words(&[0, 1]), &entry]),
            &atom(b"stts", &[&words(&[0, count]), &words(&durations)]),
            &atom(b"stss", &[&words(&[0, keys.len() as u32]), &words(&keys)]),
            &atom(b"stsc", &[&words(&[0, 1, 1, count, 1])]),
            &atom(b"stsz", &[&words(&[0, 0, count]), &words(&sizes)]),
            &atom(b"stco", &[&words(&[0, 1, data_at])]),
        ],
    );
    let info = atom(
        b"minf",
        &[
            &atom(b"vmhd", &[&words(&[1, 0, 0])]),
            &data_in_this_file(),
            &table,
        ],
    );
    atom(
        b"trak",
        &[
            &track_head(1, shown, 0, (pictures.width, pictures.height)),
            &media(MILLISECONDS, pictures.length_ms, b"vide", b"Video\0", &info),
        ],
    )
}

/// Profile and level are the three bytes behind the first one of the sequence.
fn decoder(pictures: &Pictures) -> Vec<u8> {
    let (sequence, picture) = (&pictures.sequence, &pictures.picture);
    let level = sequence.get(1..4).unwrap_or(&[0x42, 0xE0, 0x1F]);
    atom(
        b"avcC",
        &[
            &[1],
            level,
            // Lengths have four bytes, one sequence follows.
            &[0xFF, 0xE1],
            &(sequence.len() as u16).to_be_bytes(),
            sequence,
            &[1],
            &(picture.len() as u16).to_be_bytes(),
            picture,
        ],
    )
}

fn sound_track(sound: &Sound, sound_at: u32) -> Vec<u8> {
    let count = sound.packets.len() as u32;
    let sizes: Vec<u32> = (sound.packets.iter())
        .map(|packet| packet.len() as u32)
        .collect();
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
    let info = atom(
        b"minf",
        &[
            &atom(b"smhd", &[&words(&[0, 0])]),
            &data_in_this_file(),
            &table,
        ],
    );
    let edit = atom(
        b"elst",
        &[&words(&[0, 1, sound.heard, sound.skip, 0x1_0000])],
    );
    atom(
        b"trak",
        &[
            &track_head(2, sound.heard, 0x0100_0000, (0, 0)),
            &atom(b"edts", &[&edit]),
            &media(RATE, count * FRAME, b"soun", b"Sound\0", &info),
        ],
    )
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
