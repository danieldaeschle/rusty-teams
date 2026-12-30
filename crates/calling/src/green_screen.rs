//! "Green Screen" of desktop Teams: with a screen of one colour behind the person, a virtual
//! background replaces that colour instead of what the model takes for the room.
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::mask::Mask;

/// Distance from the screen's colour, as a share of its own saturation.
const SCREEN_REACH: f32 = 0.45;
const PERSON_REACH: f32 = 0.75;
/// Below this saturation (of 255) the brightness has to tell the screen from the person too.
const COLORFUL: f32 = 24.;
const PALE_REACH: f32 = 24.;
/// Share of the frame the screen must fill. With less of it the user sits somewhere else, and
/// keying would show the room.
const SCREEN_SHARE: f32 = 0.1;
const SCREEN_SHARE_KEPT: f32 = 0.05;
const COLOR_COLUMNS: usize = 96;
const COLOR_ROWS: usize = 54;

/// The colour of the screen, as red, green and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenColor(pub [u8; 3]);

impl ScreenColor {
    pub fn to_hex(self) -> String {
        let [red, green, blue] = self.0;
        format!("{red:02x}{green:02x}{blue:02x}")
    }

    pub fn from_hex(text: &str) -> Option<Self> {
        let value = u32::from_str_radix(text, 16).ok()?;
        let [_, red, green, blue] = value.to_be_bytes();
        (text.len() == 6).then_some(ScreenColor([red, green, blue]))
    }

    /// BT.601 limited range, as the camera frames are.
    fn yuv(self) -> [f32; 3] {
        let [red, green, blue] = self.0.map(f32::from);
        [
            16. + 0.257 * red + 0.504 * green + 0.098 * blue,
            128. - 0.148 * red - 0.291 * green + 0.439 * blue,
            128. + 0.439 * red - 0.368 * green - 0.071 * blue,
        ]
    }

    fn from_yuv([luma, blue, red]: [f32; 3]) -> Self {
        let (luma, blue, red) = (1.164 * (luma - 16.), blue - 128., red - 128.);
        ScreenColor(
            [
                luma + 1.596 * red,
                luma - 0.392 * blue - 0.813 * red,
                luma + 2.017 * blue,
            ]
            .map(|channel| channel.round().clamp(0., 255.) as u8),
        )
    }
}

/// Finds the screen in the frames. Remembers whether the last one had it.
#[derive(Default)]
pub(crate) struct ScreenKey {
    found: bool,
}

impl ScreenKey {
    /// Everything that does not have the screen's colour, or `None` without a screen.
    pub(crate) fn mask(&mut self, buffer: &I420Buffer, color: ScreenColor) -> Option<Mask> {
        let mask = everything_but(buffer, color);
        let screen = mask.values.iter().filter(|value| **value < 0.5).count();
        let needed = match self.found {
            true => SCREEN_SHARE_KEPT,
            false => SCREEN_SHARE,
        };
        self.found = screen as f32 >= needed * mask.values.len() as f32;
        self.found.then_some(mask)
    }

    pub(crate) fn forget(&mut self) {
        self.found = false;
    }
}

fn everything_but(buffer: &I420Buffer, color: ScreenColor) -> Mask {
    let (width, height) = (buffer.width() as usize, buffer.height() as usize);
    let (columns, rows) = (width.div_ceil(2), height.div_ceil(2));
    let (luma_stride, blue_stride, red_stride) = buffer.strides();
    let (luma, blue, red) = buffer.data();
    let [key_luma, key_blue, key_red] = color.yuv();
    let saturation = (key_blue - 128.).hypot(key_red - 128.);
    let reach = saturation.max(PALE_REACH);
    let luma_weight = (1. - saturation / COLORFUL).max(0.);
    let (near, far) = (reach * SCREEN_REACH, reach * PERSON_REACH);
    let mut values = Vec::with_capacity(columns * rows);
    for row in 0..rows {
        let blue_row = &blue[row * blue_stride as usize..][..columns];
        let red_row = &red[row * red_stride as usize..][..columns];
        let luma_row = &luma[row * 2 * luma_stride as usize..][..width];
        for column in 0..columns {
            let blue_away = f32::from(blue_row[column]) - key_blue;
            let red_away = f32::from(red_row[column]) - key_red;
            let luma_away = (f32::from(luma_row[column * 2]) - key_luma) * luma_weight;
            let distance =
                (blue_away * blue_away + red_away * red_away + luma_away * luma_away).sqrt();
            let share = ((distance - near) / (far - near)).clamp(0., 1.);
            values.push(share * share * (3. - 2. * share));
        }
    }
    Mask::new(columns, rows, values).into_matte().into_tight()
}

/// The colours of one camera frame, to pick the screen's from.
pub struct CameraColors {
    width: u32,
    height: u32,
    cells: Vec<ScreenColor>,
}

impl CameraColors {
    pub fn of(buffer: &I420Buffer) -> Self {
        let (width, height) = (buffer.width() as usize, buffer.height() as usize);
        let (luma_stride, blue_stride, red_stride) = buffer.strides();
        let (luma, blue, red) = buffer.data();
        let mean = |plane: &[u8], stride: u32, size: (usize, usize), column, row| {
            let span = |index: usize, count: usize, length: usize| {
                let start = index * length / count;
                start..((index + 1) * length / count).clamp(start + 1, length)
            };
            let columns = span(column, COLOR_COLUMNS, size.0);
            let rows = span(row, COLOR_ROWS, size.1);
            let count = columns.len() * rows.len();
            let sum: u32 = rows
                .flat_map(|row| &plane[row * stride as usize..][columns.clone()])
                .map(|value| u32::from(*value))
                .sum();
            sum as f32 / count as f32
        };
        let chroma = (width.div_ceil(2), height.div_ceil(2));
        let cells = (0..COLOR_COLUMNS * COLOR_ROWS)
            .map(|index| {
                let (column, row) = (index % COLOR_COLUMNS, index / COLOR_COLUMNS);
                ScreenColor::from_yuv([
                    mean(luma, luma_stride, (width, height), column, row),
                    mean(blue, blue_stride, chroma, column, row),
                    mean(red, red_stride, chroma, column, row),
                ])
            })
            .collect();
        CameraColors {
            width: width as u32,
            height: height as u32,
            cells,
        }
    }

    /// The colour at a place (0..1) of an area that the picture covers, cut where it does not fit.
    pub fn at(&self, (x, y): (f32, f32), aspect: f32, mirrored: bool) -> ScreenColor {
        let own = self.width as f32 / self.height as f32;
        let (shown_x, shown_y) = ((aspect / own).min(1.), (own / aspect).min(1.));
        let place = |share: f32, shown: f32, count: usize| {
            let share = 0.5 + (share - 0.5) * shown;
            ((share * count as f32) as usize).min(count - 1)
        };
        let x = if mirrored { 1. - x } else { x };
        self.cells[place(y, shown_y, COLOR_ROWS) * COLOR_COLUMNS + place(x, shown_x, COLOR_COLUMNS)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREEN: ScreenColor = ScreenColor([60, 150, 70]);
    const SKIN: ScreenColor = ScreenColor([200, 150, 125]);

    /// Each column of the frame gets the colour that `color` has for it.
    fn frame(color: impl Fn(usize) -> ScreenColor) -> I420Buffer {
        let (width, height) = (192, 108);
        let mut buffer = I420Buffer::new(width, height);
        let (luma_stride, blue_stride, red_stride) = buffer.strides();
        let (luma, blue, red) = buffer.data_mut();
        for row in 0..height as usize {
            for column in 0..width as usize {
                let [y, u, v] = color(column).yuv().map(|value| value.round() as u8);
                luma[row * luma_stride as usize + column] = y;
                blue[row / 2 * blue_stride as usize + column / 2] = u;
                red[row / 2 * red_stride as usize + column / 2] = v;
            }
        }
        buffer
    }

    #[test]
    fn the_screen_goes_also_in_its_shadow_and_the_person_stays() {
        let shadow = ScreenColor([42, 105, 49]);
        let clothes = [
            SKIN,
            ScreenColor([20, 20, 22]),
            ScreenColor([235, 235, 235]),
            ScreenColor([40, 60, 140]),
        ];
        let picture = frame(|column| match column / 32 {
            0 => GREEN,
            1 => shadow,
            index => clothes[index - 2],
        });
        let mask = ScreenKey::default().mask(&picture, GREEN).unwrap();
        assert!(mask.matte && mask.tight);
        for (column, value) in mask.values[..mask.width].iter().enumerate() {
            let expected = if column < 32 { 0. } else { 1. };
            assert_eq!(*value, expected, "column {column}");
        }
    }

    #[test]
    fn a_white_screen_does_not_take_the_dark_clothes_with_it() {
        let white = ScreenColor([230, 230, 230]);
        let picture = frame(|column| match column / 64 {
            0 => white,
            1 => ScreenColor([40, 40, 40]),
            _ => SKIN,
        });
        let mask = ScreenKey::default().mask(&picture, white).unwrap();
        assert_eq!(mask.values[0], 0.);
        assert!(mask.values[40] == 1. && mask.values[80] == 1.);
    }

    #[test]
    fn a_room_without_the_screen_is_not_keyed() {
        let with_screen = |columns: usize| {
            frame(move |column| match column < columns {
                true => GREEN,
                false => SKIN,
            })
        };
        let mut key = ScreenKey::default();
        assert!(key.mask(&with_screen(0), GREEN).is_none());
        assert!(key.mask(&with_screen(14), GREEN).is_none(), "7 percent");
        assert!(key.mask(&with_screen(96), GREEN).is_some());
        assert!(key.mask(&with_screen(14), GREEN).is_some(), "found before");
        assert!(key.mask(&with_screen(4), GREEN).is_none());
    }

    #[test]
    fn the_picked_colour_is_the_one_under_the_pointer() {
        let colors = CameraColors::of(&frame(|column| match column < 96 {
            true => GREEN,
            false => SKIN,
        }));
        let near = |one: ScreenColor, other: ScreenColor| {
            (0..3).all(|index| one.0[index].abs_diff(other.0[index]) <= 4)
        };
        assert!(near(colors.at((0.2, 0.5), 16. / 9., false), GREEN));
        assert!(near(colors.at((0.2, 0.5), 16. / 9., true), SKIN));
        assert!(near(colors.at((0., 0.), 1., false), GREEN));
        assert!(near(colors.at((1., 1.), 1., false), SKIN));
    }

    #[test]
    fn a_colour_survives_the_round_trip_through_its_text() {
        assert_eq!(ScreenColor::from_hex(&GREEN.to_hex()), Some(GREEN));
        for text in ["", "fff", "zzzzzz", "00ff00ff"] {
            assert_eq!(ScreenColor::from_hex(text), None);
        }
    }
}
