//! The demo chat video clip: a short portrait AVI with uncompressed frames,
//! so every player decodes it without codecs and nothing is fetched.

use std::path::{Path, PathBuf};

use image::RgbImage;

use crate::demo_gifs::hsv;

pub const CLIP_NAME: &str = "demo-clip.avi";
pub const POSTER_NAME: &str = "demo-clip-poster.png";
pub const SIZE: (u32, u32) = (180, 320);
pub const FRAMES_PER_SECOND: u32 = 10;
pub const FRAME_COUNT: u32 = 30;

const AVIF_HASINDEX: u32 = 0x10;
const AVIIF_KEYFRAME: u32 = 0x10;
const FRAME_CHUNK: &[u8; 4] = b"00db";

/// Writes the clip and its poster frame into `directory`.
pub fn write(directory: &Path) -> Option<(PathBuf, PathBuf)> {
    let clip = directory.join(CLIP_NAME);
    std::fs::write(&clip, avi()).ok()?;
    let poster = directory.join(POSTER_NAME);
    frame_image(0).save(&poster).ok()?;
    Some((clip, poster))
}

pub fn avi() -> Vec<u8> {
    let (width, height) = SIZE;
    encode_avi(width, height, FRAMES_PER_SECOND, FRAME_COUNT, frame_image)
}

fn frame_image(index: u32) -> RgbImage {
    let (width, height) = SIZE;
    let progress = index as f32 / FRAME_COUNT as f32;
    let center_x = width as f32 * 0.5;
    let center_y = height as f32 * (0.2 + 0.6 * progress);
    let radius = width as f32 * 0.18;
    let mut image = RgbImage::new(width, height);
    for (y, row) in image.enumerate_rows_mut() {
        let shade = 0.3 + 0.4 * (y as f32 / height as f32);
        let background = hsv(200. + progress * 120., 0.55, shade);
        let dy = y as f32 - center_y;
        for (x, _, pixel) in row {
            let dx = x as f32 - center_x;
            pixel.0 = if dx * dx + dy * dy < radius * radius {
                [255, 255, 255]
            } else {
                background
            };
        }
    }
    image
}

fn encode_avi(
    width: u32,
    height: u32,
    frames_per_second: u32,
    frame_count: u32,
    frame: impl Fn(u32) -> RgbImage,
) -> Vec<u8> {
    let row_bytes = (width * 3).next_multiple_of(4);
    let frame_bytes = row_bytes * height;

    let mut main_header = Vec::with_capacity(56);
    for value in [
        1_000_000 / frames_per_second,
        frame_bytes * frames_per_second,
        0,
        AVIF_HASINDEX,
        frame_count,
        0,
        1,
        frame_bytes,
        width,
        height,
        0,
        0,
        0,
        0,
    ] {
        main_header.extend_from_slice(&value.to_le_bytes());
    }

    let mut stream_header = Vec::with_capacity(56);
    stream_header.extend_from_slice(b"vids");
    stream_header.extend_from_slice(b"DIB ");
    for value in [0, 0, 0, 1, frames_per_second, 0, frame_count, frame_bytes] {
        stream_header.extend_from_slice(&u32::to_le_bytes(value));
    }
    stream_header.extend_from_slice(&u32::MAX.to_le_bytes());
    stream_header.extend_from_slice(&0u32.to_le_bytes());
    for value in [0, 0, width as u16, height as u16] {
        stream_header.extend_from_slice(&u16::to_le_bytes(value));
    }

    let mut format = Vec::with_capacity(40);
    format.extend_from_slice(&40u32.to_le_bytes());
    format.extend_from_slice(&(width as i32).to_le_bytes());
    // Positive height: rows are stored bottom-up.
    format.extend_from_slice(&(height as i32).to_le_bytes());
    format.extend_from_slice(&1u16.to_le_bytes());
    format.extend_from_slice(&24u16.to_le_bytes());
    for value in [0, frame_bytes, 0, 0, 0, 0] {
        format.extend_from_slice(&u32::to_le_bytes(value));
    }

    let mut stream_list = Vec::new();
    chunk(&mut stream_list, b"strh", &stream_header);
    chunk(&mut stream_list, b"strf", &format);
    let mut header_list = Vec::new();
    chunk(&mut header_list, b"avih", &main_header);
    list(&mut header_list, b"strl", &stream_list);

    let mut movie = Vec::with_capacity(((frame_bytes + 8) * frame_count) as usize);
    let mut index = Vec::with_capacity(16 * frame_count as usize);
    let mut pixels = vec![0; frame_bytes as usize];
    for number in 0..frame_count {
        let image = frame(number);
        for (row, line) in pixels.chunks_exact_mut(row_bytes as usize).enumerate() {
            let source_row = height as usize - 1 - row;
            let source = &image.as_raw()[source_row * width as usize * 3..][..width as usize * 3];
            for (target, rgb) in line
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(source.as_chunks::<3>().0)
            {
                *target = [rgb[2], rgb[1], rgb[0]];
            }
        }
        // Offsets count from the "movi" list type, so the first chunk is at 4.
        let offset = 4 + movie.len() as u32;
        chunk(&mut movie, FRAME_CHUNK, &pixels);
        index.extend_from_slice(FRAME_CHUNK);
        for value in [AVIIF_KEYFRAME, offset, frame_bytes] {
            index.extend_from_slice(&value.to_le_bytes());
        }
    }

    let mut body = Vec::with_capacity(movie.len() + index.len() + header_list.len() + 64);
    body.extend_from_slice(b"AVI ");
    list(&mut body, b"hdrl", &header_list);
    list(&mut body, b"movi", &movie);
    chunk(&mut body, b"idx1", &index);
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(0);
    }
}

fn list(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn find(bytes: &[u8], id: &[u8]) -> usize {
        bytes.windows(4).position(|window| window == id).unwrap()
    }

    #[test]
    fn clip_is_a_riff_avi_whose_index_points_at_every_frame() {
        let bytes = avi();
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(u32_at(&bytes, 4) as usize, bytes.len() - 8);
        assert_eq!(&bytes[8..12], b"AVI ");

        let avih = find(&bytes, b"avih") + 8;
        assert_eq!(u32_at(&bytes, avih + 16), FRAME_COUNT);
        assert_eq!((u32_at(&bytes, avih + 32), u32_at(&bytes, avih + 36)), SIZE);

        let movi = find(&bytes, b"movi");
        let idx1 = find(&bytes, b"idx1");
        assert_eq!(u32_at(&bytes, idx1 + 4), 16 * FRAME_COUNT);
        let frame_bytes = SIZE.0 * 3 * SIZE.1;
        for entry in 0..FRAME_COUNT as usize {
            let at = idx1 + 8 + entry * 16;
            assert_eq!(&bytes[at..at + 4], FRAME_CHUNK);
            let chunk = movi + u32_at(&bytes, at + 8) as usize;
            assert_eq!(&bytes[chunk..chunk + 4], FRAME_CHUNK, "entry {entry}");
            assert_eq!(u32_at(&bytes, chunk + 4), frame_bytes);
        }
    }

    #[test]
    fn rows_are_stored_bottom_up_as_bgr_padded_to_four_bytes() {
        let red_top = |_| {
            RgbImage::from_fn(3, 2, |_, y| {
                image::Rgb(if y == 0 { [255, 0, 0] } else { [0, 0, 255] })
            })
        };
        let bytes = encode_avi(3, 2, 1, 1, red_top);
        let pixels = find(&bytes, FRAME_CHUNK) + 8;
        let row_bytes = 12;
        assert_eq!(u32_at(&bytes, pixels - 4), row_bytes * 2);
        let rows = &bytes[pixels..pixels + 2 * row_bytes as usize];
        assert_eq!(&rows[..3], &[255, 0, 0], "bottom row first, blue in BGR");
        assert_eq!(&rows[9..12], &[0, 0, 0], "padding");
        assert_eq!(&rows[12..15], &[0, 0, 255], "top row last, red in BGR");
    }

    #[test]
    fn write_puts_the_clip_and_a_portrait_poster_in_the_directory() {
        let directory = tempfile::tempdir().unwrap();
        let (clip, poster) = write(directory.path()).unwrap();
        assert!(std::fs::read(clip).unwrap().starts_with(b"RIFF"));
        assert_eq!(image::image_dimensions(poster).unwrap(), SIZE);
    }
}
