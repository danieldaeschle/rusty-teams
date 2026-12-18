//! Teams maps the colours of pasted HTML onto its compose palettes: a colour within a CIE94
//! distance of 15 from a palette colour becomes that colour, anything further is dropped. A
//! list of page and theme backgrounds is never a highlight. Source: the Teams web client's
//! paste style normalizer.

/// The compose font colours, in Teams' order.
const FONT_COLORS: [u32; 8] = [
    0xB6424C, 0xCD5937, 0xFDC030, 0xBDCB4C, 0x2B9B62, 0x37797B, 0x1E53A3, 0xA5397A,
];

/// The compose highlight colours, in Teams' order.
const HIGHLIGHT_COLORS: [u32; 8] = [
    0xDF9299, 0xF4A593, 0xFDD472, 0xE5F18F, 0x82CDA8, 0x9DD9DB, 0xC7D4E8, 0xEBD3E1,
];

/// Backgrounds of Teams, Office and common pages that Teams drops before matching.
const PAGE_BACKGROUNDS: [u32; 26] = [
    0xF5F5F5, 0xFAFAFA, 0xFFFFFF, 0xF7F8F8, 0xFAFBFB, 0xF4F6F6, 0x000000, 0x404045, 0x3D3D42,
    0x38383D, 0x343439, 0xE0E0ED, 0xFCFCFB, 0xF4F3F2, 0xF9F8F7, 0x2B2A2A, 0x262525, 0x292828,
    0xF3F2F1, 0x2D2C2C, 0xE5E5F1, 0x3A3B55, 0x201F1F, 0x323130, 0x3B3C54, 0xC6C6C6,
];

const MAX_DISTANCE: f64 = 15.;

pub(super) fn text_color(color: u32) -> Option<u32> {
    if FONT_COLORS.contains(&color) {
        return Some(color);
    }
    nearest(color, &FONT_COLORS)
}

pub(super) fn highlight(color: u32) -> Option<u32> {
    if PAGE_BACKGROUNDS.contains(&color) {
        return None;
    }
    nearest(color, &HIGHLIGHT_COLORS)
}

fn nearest(color: u32, palette: &[u32]) -> Option<u32> {
    let lab = lab(color);
    palette
        .iter()
        .map(|&candidate| (candidate, distance(lab, self::lab(candidate))))
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .filter(|(_, distance)| *distance <= MAX_DISTANCE)
        .map(|(candidate, _)| candidate)
}

/// CIE94 with graphic arts weights, measured from the pasted colour.
fn distance(pasted: [f64; 3], palette: [f64; 3]) -> f64 {
    let [lightness, a, b] = pasted;
    let [palette_lightness, palette_a, palette_b] = palette;
    let chroma = a.hypot(b);
    let delta_chroma = chroma - palette_a.hypot(palette_b);
    let delta_hue = ((a - palette_a).powi(2) + (b - palette_b).powi(2) - delta_chroma.powi(2))
        .max(0.)
        .sqrt();
    let chroma_term = delta_chroma / (1. + 0.045 * chroma);
    let hue_term = delta_hue / (1. + 0.015 * chroma);
    ((lightness - palette_lightness).powi(2) + chroma_term.powi(2) + hue_term.powi(2)).sqrt()
}

/// CIE L*a*b* of an sRGB colour, D65 white.
fn lab(color: u32) -> [f64; 3] {
    let linear = |shift: u32| {
        let channel = f64::from(color >> shift & 0xff) / 255.;
        if channel > 0.04045 {
            ((channel + 0.055) / 1.055).powf(2.4)
        } else {
            channel / 12.92
        }
    };
    let (red, green, blue) = (linear(16), linear(8), linear(0));
    let curve = |value: f64| {
        if value > 0.008856 {
            value.cbrt()
        } else {
            7.787 * value + 16. / 116.
        }
    };
    let x = curve((0.4124 * red + 0.3576 * green + 0.1805 * blue) / 0.95047);
    let y = curve(0.2126 * red + 0.7152 * green + 0.0722 * blue);
    let z = curve((0.0193 * red + 0.1192 * green + 0.9505 * blue) / 1.08883);
    [116. * y - 16., 500. * (x - y), 200. * (y - z)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the Teams web client kept when these colours were pasted into its compose box.
    #[test]
    fn colours_map_like_the_teams_compose_box() {
        assert_eq!(highlight(0xF8F8F8), None);
        assert_eq!(highlight(0x1F1F1F), None);
        assert_eq!(highlight(0x002B36), None);
        assert_eq!(highlight(0x808080), None);
        assert_eq!(highlight(0x000000), None);
        assert_eq!(highlight(0xC0C0C0), Some(0xC7D4E8));
        assert_eq!(highlight(0xFFFF00), Some(0xE5F18F));
        assert_eq!(highlight(0xFDD472), Some(0xFDD472));
        assert_eq!(highlight(0xFFFFFF), None);
        assert_eq!(text_color(0xFF0000), Some(0xCD5937));
        assert_eq!(text_color(0xB6424C), Some(0xB6424C));
        assert_eq!(text_color(0x808080), None);
        assert_eq!(text_color(0x000000), None);
        assert_eq!(text_color(0xE6E6E6), None);
        assert_eq!(text_color(0x93A1A1), None);
    }
}
