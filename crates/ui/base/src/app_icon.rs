use std::{cell::RefCell, io::Cursor, sync::Arc};

pub const ORIGINAL: &[u8] = include_bytes!("../../../app/assets/icon/teams-fast-256.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppIcon {
    #[default]
    RustyTeams,
    Accent(u32),
}

impl AppIcon {
    pub fn png(self) -> Arc<[u8]> {
        let Self::Accent(rgb) = self else {
            static ORIGINAL_PNG: std::sync::OnceLock<Arc<[u8]>> = std::sync::OnceLock::new();
            return ORIGINAL_PNG.get_or_init(|| ORIGINAL.into()).clone();
        };
        // The tray, window and title bar share a render. Custom themes can
        // change indefinitely, so retain only the latest colour.
        thread_local! {
            static LAST: RefCell<Option<(u32, Arc<[u8]>)>> = const { RefCell::new(None) };
        }
        LAST.with_borrow_mut(|last| {
            if let Some((key, bytes)) = last
                && *key == rgb
            {
                return bytes.clone();
            }
            let bytes = render(rgb).unwrap_or_else(|_| ORIGINAL.into());
            *last = Some((rgb, bytes.clone()));
            bytes
        })
    }
}

fn render(rgb: u32) -> image::ImageResult<Arc<[u8]>> {
    let mut image = image::load_from_memory(ORIGINAL)?.into_rgba8();
    let [_, r, g, b] = rgb.to_be_bytes();
    // Use the source's rust channel as a shading mask. Normalize brightness
    // so even near-black accents stay legible on the dark tile.
    let peak = r.max(g).max(b);
    let tint = if peak == 0 {
        [0.6; 3]
    } else {
        [r, g, b].map(|v| f32::from(v) / f32::from(peak))
    };
    for pixel in image.pixels_mut() {
        let [red, green, blue, _] = pixel.0;
        let high = f32::from(red.max(green).max(blue));
        let low = f32::from(red.min(green).min(blue));
        // Keep neutral sheen and shadows.
        for (channel, factor) in pixel.0[..3].iter_mut().zip(tint) {
            *channel = (low + (high - low) * (0.15 + 0.85 * factor)).round() as u8;
        }
    }
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_keeps_the_silhouette_and_shading_for_each_accent() {
        let original = image::load_from_memory(ORIGINAL).unwrap().into_rgba8();
        for (rgb, primary) in [(0xc02020, 0), (0x17b24a, 1), (0x5b5fc7, 2)] {
            let icon = AppIcon::Accent(rgb);
            let bytes = icon.png();
            assert!(Arc::ptr_eq(&bytes, &icon.png()));
            let image = image::load_from_memory(&bytes).unwrap().into_rgba8();
            assert_eq!(original.dimensions(), image.dimensions());
            assert!(
                original
                    .pixels()
                    .zip(image.pixels())
                    .all(|(a, b)| a[3] == b[3])
            );
            let bar = image[(128, 80)];
            assert!(bar[primary] > bar[(primary + 1) % 3]);
            assert!(bar[primary] > image[(128, 160)][primary]);
            assert!(image[(128, 160)][primary] > image[(40, 160)][primary]);
        }
    }
}
