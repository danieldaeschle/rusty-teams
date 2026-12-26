use image::{ImageFormat, RgbaImage, imageops};
use std::io::Cursor;

/// Match the bundle's 824 points of artwork in a 1024-point square.
/// Keep the full-bleed artwork in the menu bar and settings.
pub(super) fn padded_icon(png: &[u8]) -> image::ImageResult<Vec<u8>> {
    let source = image::load_from_memory(png)?.into_rgba8();
    let margin = (source.width() * 100 + 412) / 824;
    let mut canvas = RgbaImage::new(source.width() + 2 * margin, source.height() + 2 * margin);
    imageops::replace(&mut canvas, &source, margin.into(), margin.into());
    let mut out = Cursor::new(Vec::new());
    canvas.write_to(&mut out, ImageFormat::Png)?;
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_base::app_icon::AppIcon;

    #[test]
    fn blue_matches_bundled_dock_footprint() {
        let blue = padded_icon(&AppIcon::Accent(0x5b5fc7).png()).unwrap();
        let red = include_bytes!("../../../../../app/assets/icon/teams-rust-macos-1024.png");
        let bounds = |png: &[u8]| {
            let image = image::load_from_memory(png).unwrap().into_rgba8();
            let mut edges = [1_f32; 4];
            for (x, y, p) in image.enumerate_pixels() {
                if p[3] >= 128 {
                    let gaps = [x, y, image.width() - 1 - x, image.height() - 1 - y];
                    for (edge, gap) in edges.iter_mut().zip(gaps) {
                        *edge = edge.min(gap as f32 / image.width() as f32);
                    }
                }
            }
            edges
        };
        for (a, b) in bounds(&blue).into_iter().zip(bounds(red)) {
            assert!((a - b).abs() < 0.002);
        }
    }
}
