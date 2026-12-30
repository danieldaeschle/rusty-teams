use std::time::Duration;

use crate::model::CAPTION_SHOWN;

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

/// How much room the captions take. Medium is the default of Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionHeight {
    Small,
    #[default]
    Medium,
    Large,
}

impl CaptionHeight {
    pub const ALL: [CaptionHeight; 3] = [
        CaptionHeight::Small,
        CaptionHeight::Medium,
        CaptionHeight::Large,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CaptionHeight::Small => crate::i18n::tr_static("calls.model.size_small"),
            CaptionHeight::Medium => crate::i18n::tr_static("calls.model.size_medium"),
            CaptionHeight::Large => crate::i18n::tr_static("calls.model.size_large"),
        }
    }

    /// How many captions stand below each other at most.
    pub fn captions(self) -> usize {
        match self {
            CaptionHeight::Small => 1,
            CaptionHeight::Medium => 2,
            CaptionHeight::Large => 5,
        }
    }

    /// How long a caption stays. A large area needs more time, or it never fills.
    pub fn shown(self) -> Duration {
        match self {
            CaptionHeight::Small | CaptionHeight::Medium => CAPTION_SHOWN,
            CaptionHeight::Large => CAPTION_SHOWN * 4,
        }
    }

    pub fn meta(self) -> &'static str {
        match self {
            CaptionHeight::Small => "small",
            CaptionHeight::Medium => "medium",
            CaptionHeight::Large => "large",
        }
    }

    pub fn from_meta(value: &str) -> CaptionHeight {
        match value {
            "small" => CaptionHeight::Small,
            "large" => CaptionHeight::Large,
            _ => CaptionHeight::Medium,
        }
    }
}

/// The colours Teams offers for the caption text and for the box behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionColor {
    White,
    Black,
    Yellow,
    Green,
    Blue,
    Red,
    Aqua,
}

impl CaptionColor {
    pub const ALL: [CaptionColor; 7] = [
        CaptionColor::White,
        CaptionColor::Black,
        CaptionColor::Red,
        CaptionColor::Green,
        CaptionColor::Blue,
        CaptionColor::Yellow,
        CaptionColor::Aqua,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CaptionColor::White => crate::i18n::tr_static("calls.model.color_white"),
            CaptionColor::Black => crate::i18n::tr_static("calls.model.color_black"),
            CaptionColor::Yellow => crate::i18n::tr_static("shared_tab.color_yellow"),
            CaptionColor::Green => crate::i18n::tr_static("shared_tab.color_green"),
            CaptionColor::Blue => crate::i18n::tr_static("shared_tab.color_blue"),
            CaptionColor::Red => crate::i18n::tr_static("shared_tab.color_red"),
            CaptionColor::Aqua => crate::i18n::tr_static("calls.model.color_aqua"),
        }
    }

    pub fn rgb(self) -> u32 {
        match self {
            CaptionColor::White => 0xffffff,
            CaptionColor::Black => 0x000000,
            CaptionColor::Yellow => 0xffff00,
            CaptionColor::Green => 0x00ff00,
            CaptionColor::Blue => 0x0000cc,
            CaptionColor::Red => 0xff0000,
            CaptionColor::Aqua => 0x00ffff,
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

    pub fn meta(self) -> &'static str {
        match self {
            CaptionColor::White => "white",
            CaptionColor::Black => "black",
            CaptionColor::Yellow => "yellow",
            CaptionColor::Green => "green",
            CaptionColor::Blue => "blue",
            CaptionColor::Red => "red",
            CaptionColor::Aqua => "aqua",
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

    pub fn with_text(self, text: CaptionColor) -> CaptionColors {
        CaptionColors { text, ..self }
    }

    pub fn with_background(self, background: CaptionColor) -> CaptionColors {
        CaptionColors { background, ..self }
    }

    pub fn from_meta(text: Option<&str>, background: Option<&str>) -> CaptionColors {
        let default = CaptionColors::default();
        let color = |value: Option<&str>| value.and_then(CaptionColor::from_meta);
        CaptionColors {
            text: color(text).unwrap_or(default.text),
            background: color(background).unwrap_or(default.background),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CaptionColor, CaptionColors};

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
