#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl CaptionSize {
    pub const ALL: [CaptionSize; 3] = [CaptionSize::Small, CaptionSize::Medium, CaptionSize::Large];

    pub fn label(self) -> &'static str {
        match self {
            CaptionSize::Small => crate::i18n::tr_static("calls.model.size_small"),
            CaptionSize::Medium => crate::i18n::tr_static("calls.model.size_medium"),
            CaptionSize::Large => crate::i18n::tr_static("calls.model.size_large"),
        }
    }

    pub fn text_size(self) -> f32 {
        match self {
            CaptionSize::Small => 13.,
            CaptionSize::Medium => 16.,
            CaptionSize::Large => 21.,
        }
    }

    pub fn meta(self) -> &'static str {
        match self {
            CaptionSize::Small => "small",
            CaptionSize::Medium => "medium",
            CaptionSize::Large => "large",
        }
    }

    pub fn from_meta(value: &str) -> CaptionSize {
        match value {
            "small" => CaptionSize::Small,
            "large" => CaptionSize::Large,
            _ => CaptionSize::Medium,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionPosition {
    #[default]
    Bottom,
    Top,
}

impl CaptionPosition {
    pub const ALL: [CaptionPosition; 2] = [CaptionPosition::Bottom, CaptionPosition::Top];

    pub fn label(self) -> &'static str {
        match self {
            CaptionPosition::Bottom => crate::i18n::tr_static("calls.model.position_bottom"),
            CaptionPosition::Top => crate::i18n::tr_static("calls.model.position_top"),
        }
    }

    pub fn meta(self) -> &'static str {
        match self {
            CaptionPosition::Bottom => "bottom",
            CaptionPosition::Top => "top",
        }
    }

    pub fn from_meta(value: &str) -> CaptionPosition {
        match value {
            "top" => CaptionPosition::Top,
            _ => CaptionPosition::Bottom,
        }
    }
}

/// The colours of the caption text and of the box behind it. Every light colour can be
/// read on every dark one, and no other pair can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionColor {
    White,
    Black,
    Yellow,
    Green,
    Blue,
}

impl CaptionColor {
    pub const ALL: [CaptionColor; 5] = [
        CaptionColor::White,
        CaptionColor::Black,
        CaptionColor::Yellow,
        CaptionColor::Green,
        CaptionColor::Blue,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CaptionColor::White => crate::i18n::tr_static("calls.model.color_white"),
            CaptionColor::Black => crate::i18n::tr_static("calls.model.color_black"),
            CaptionColor::Yellow => crate::i18n::tr_static("shared_tab.color_yellow"),
            CaptionColor::Green => crate::i18n::tr_static("shared_tab.color_green"),
            CaptionColor::Blue => crate::i18n::tr_static("shared_tab.color_blue"),
        }
    }

    pub fn rgb(self) -> u32 {
        match self {
            CaptionColor::White => 0xffffff,
            CaptionColor::Black => 0x000000,
            CaptionColor::Yellow => 0xffff00,
            CaptionColor::Green => 0x00ff00,
            CaptionColor::Blue => 0x0000cc,
        }
    }

    /// How much the box covers the video behind it. Black text on a light box needs more
    /// than white text on a black one, or a dark video makes the box too dark.
    pub fn box_opacity(self) -> f32 {
        match self {
            CaptionColor::Black => 0.72,
            _ => 0.8,
        }
    }

    fn light(self) -> bool {
        match self {
            CaptionColor::White | CaptionColor::Yellow | CaptionColor::Green => true,
            CaptionColor::Black | CaptionColor::Blue => false,
        }
    }

    /// `other` when the two can be read together, else black or white.
    fn beside(self, other: CaptionColor) -> CaptionColor {
        if self.light() != other.light() {
            other
        } else if self.light() {
            CaptionColor::Black
        } else {
            CaptionColor::White
        }
    }

    pub fn meta(self) -> &'static str {
        match self {
            CaptionColor::White => "white",
            CaptionColor::Black => "black",
            CaptionColor::Yellow => "yellow",
            CaptionColor::Green => "green",
            CaptionColor::Blue => "blue",
        }
    }

    fn from_meta(value: &str) -> Option<CaptionColor> {
        CaptionColor::ALL
            .into_iter()
            .find(|color| color.meta() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptionColors {
    text: CaptionColor,
    background: CaptionColor,
}

impl Default for CaptionColors {
    fn default() -> Self {
        CaptionColors {
            text: CaptionColor::White,
            background: CaptionColor::Black,
        }
    }
}

impl CaptionColors {
    pub fn text(self) -> CaptionColor {
        self.text
    }

    pub fn background(self) -> CaptionColor {
        self.background
    }

    /// The background changes too when the text could not be read on it.
    pub fn with_text(self, text: CaptionColor) -> CaptionColors {
        CaptionColors {
            text,
            background: text.beside(self.background),
        }
    }

    /// The text changes too when it could not be read on the background.
    pub fn with_background(self, background: CaptionColor) -> CaptionColors {
        CaptionColors {
            text: background.beside(self.text),
            background,
        }
    }

    pub fn from_meta(text: Option<&str>, background: Option<&str>) -> CaptionColors {
        let default = CaptionColors::default();
        let color = |value: Option<&str>| value.and_then(CaptionColor::from_meta);
        CaptionColors {
            text: color(text).unwrap_or(default.text),
            background: default.background,
        }
        .with_background(color(background).unwrap_or(default.background))
    }
}

#[cfg(test)]
mod tests {
    use super::{CaptionColor, CaptionColors};

    /// Luminance of the colour laid over a video of one grey, from 0 (black) to 1 (white).
    fn luminance(color: CaptionColor, opacity: f32, video: f64) -> f64 {
        let opacity = f64::from(opacity);
        let channel = |shift: u32| {
            let own = f64::from((color.rgb() >> shift) & 0xff) / 255.;
            let mixed = own * opacity + video * (1. - opacity);
            if mixed <= 0.04045 {
                mixed / 12.92
            } else {
                ((mixed + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(colors: CaptionColors, video: f64) -> f64 {
        let background = colors.background();
        let text = luminance(colors.text(), 1., video);
        let background = luminance(background, background.box_opacity(), video);
        (text.max(background) + 0.05) / (text.min(background) + 0.05)
    }

    #[test]
    fn the_captions_can_be_read_whatever_is_picked_in_any_order() {
        for first in CaptionColor::ALL {
            for second in CaptionColor::ALL {
                let text_last = CaptionColors::default()
                    .with_background(first)
                    .with_text(second);
                let background_last = CaptionColors::default()
                    .with_text(first)
                    .with_background(second);
                assert_eq!(text_last.text(), second);
                assert_eq!(background_last.background(), second);
                for colors in [text_last, background_last] {
                    for video in [0., 1.] {
                        let contrast = contrast(colors, video);
                        assert!(contrast >= 4.5, "{colors:?} over {video}: {contrast}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_readable_pair_stays_as_it_was_picked() {
        let colors = CaptionColors::default()
            .with_text(CaptionColor::Yellow)
            .with_background(CaptionColor::Blue);
        assert_eq!(colors.text(), CaptionColor::Yellow);
        assert_eq!(colors.background(), CaptionColor::Blue);
    }

    #[test]
    fn stored_colors_that_are_missing_or_unknown_fall_back() {
        let default = CaptionColors::default();
        assert_eq!(CaptionColors::from_meta(None, None), default);
        assert_eq!(CaptionColors::from_meta(Some("pink"), Some("")), default);
        assert_eq!(
            CaptionColors::from_meta(Some("yellow"), None),
            default.with_text(CaptionColor::Yellow)
        );
    }
}
