//! Plain pictures in place of those that Teams offers for a group chat.

use image::{ImageFormat, Rgba, RgbaImage};

const SIDE: u32 = 120;
const COLORS: [[u8; 3]; 7] = [
    [79, 131, 204],
    [224, 122, 95],
    [129, 178, 154],
    [226, 176, 86],
    [155, 93, 229],
    [0, 163, 196],
    [214, 92, 142],
];

pub fn picture(index: usize) -> Option<Vec<u8>> {
    let [red, green, blue] = COLORS[index % COLORS.len()];
    let corners = 3 + (index / COLORS.len()) as i32;
    let shape = RgbaImage::from_fn(SIDE, SIDE, |x, y| {
        let middle = SIDE as f32 / 2.;
        let (x, y) = (x as f32 - middle, y as f32 - middle);
        let edge = 34. + 10. * (y.atan2(x) * corners as f32).cos();
        let alpha = (edge - x.hypot(y)).clamp(0., 1.) * 255.;
        Rgba([red, green, blue, alpha as u8])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    shape.write_to(&mut png, ImageFormat::Png).ok()?;
    Some(png.into_inner())
}
