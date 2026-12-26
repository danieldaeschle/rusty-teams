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
            let bytes: Arc<[u8]> = self
                .render(false)
                .map(Into::into)
                .unwrap_or_else(|_| ORIGINAL.into());
            *last = Some((rgb, bytes.clone()));
            bytes
        })
    }

    /// Draw the diagonal bands directly onto the original. Generating two
    /// extra icons here would also evict the current account's cached PNG.
    pub fn preview_png(self) -> image::ImageResult<Vec<u8>> {
        self.render(true)
    }

    fn render(self, preview: bool) -> image::ImageResult<Vec<u8>> {
        let mut image = image::load_from_memory(ORIGINAL)?.into_rgba8();
        let center = match self {
            Self::RustyTeams => None,
            Self::Accent(rgb) => Some(tint(rgb)),
        };
        let left = tint(0x1bb795);
        let right = tint(0x8962e8);
        let width = image.width();
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            let factors = if preview && x + y < width * 3 / 4 {
                left
            } else if preview && x + y >= width * 5 / 4 {
                right
            } else if let Some(factors) = center {
                factors
            } else {
                continue;
            };
            let [red, green, blue, _] = pixel.0;
            let high = f32::from(red.max(green).max(blue));
            let low = f32::from(red.min(green).min(blue));
            // Keep neutral sheen, shadows and alpha.
            for (channel, factor) in pixel.0[..3].iter_mut().zip(factors) {
                *channel = (low + (high - low) * factor).round() as u8;
            }
        }
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::Png)?;
        Ok(out.into_inner())
    }
}

fn tint(rgb: u32) -> [f32; 3] {
    let [_, r, g, b] = rgb.to_be_bytes();
    // Use the source's rust channel as a shading mask. Normalize brightness
    // so even near-black accents stay legible on the dark tile.
    let peak = r.max(g).max(b);
    let tint = if peak == 0 {
        [0.6; 3]
    } else {
        [r, g, b].map(|v| f32::from(v) / f32::from(peak))
    };
    tint.map(|v| 0.15 + 0.85 * v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_preview_preserves_the_cached_icon_and_exact_center_band() {
        for icon in [
            AppIcon::RustyTeams,
            AppIcon::Accent(0x1984eb),
            AppIcon::Accent(0),
            AppIcon::Accent(0xffffff),
        ] {
            let bytes = icon.png();
            let preview = image::load_from_memory(&icon.preview_png().unwrap())
                .unwrap()
                .into_rgba8();
            assert!(Arc::ptr_eq(&bytes, &icon.png()));
            let source = image::load_from_memory(&bytes).unwrap().into_rgba8();
            let w = source.width();
            for (x, y, p) in source.enumerate_pixels() {
                assert_eq!(preview[(x, y)][3], p[3]);
                if (w * 3 / 4..w * 5 / 4).contains(&(x + y)) {
                    assert_eq!(&preview[(x, y)], p);
                }
            }
            assert_ne!(preview[(70, 70)], source[(70, 70)]);
            assert_ne!(preview[(180, 180)], source[(180, 180)]);
        }
    }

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
