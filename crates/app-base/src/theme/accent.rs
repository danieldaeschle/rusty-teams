//! Accent presets of the Rusty Teams scheme. Each preset is a scheme of its own, Rusty Teams
//! with the accent roles replaced; surfaces and text stay as they are.

use std::sync::OnceLock;

use super::color_math::{contrast, oklch, readable};
use super::schemes::{ColorScheme, Palette, RUSTY_TEAMS, Shade};

const NEAR_BLACK: u32 = 0x0f0f10;
const WHITE: u32 = 0xffffff;
const DROP_ALPHA: u32 = 0x14;
const DARK_SELECTION_ALPHA: u32 = 0x66;
const LIGHT_SELECTION_ALPHA: u32 = 0x40;
const AA: f64 = 4.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentPreset {
    Rust,
    Amber,
    Emerald,
    Cyan,
    Blue,
    Violet,
    Pink,
    Red,
}

impl AccentPreset {
    pub const ALL: [AccentPreset; 8] = [
        AccentPreset::Rust,
        AccentPreset::Amber,
        AccentPreset::Emerald,
        AccentPreset::Cyan,
        AccentPreset::Blue,
        AccentPreset::Violet,
        AccentPreset::Pink,
        AccentPreset::Red,
    ];

    pub fn key(self) -> &'static str {
        match self {
            AccentPreset::Rust => "rust",
            AccentPreset::Amber => "amber",
            AccentPreset::Emerald => "emerald",
            AccentPreset::Cyan => "cyan",
            AccentPreset::Blue => "blue",
            AccentPreset::Violet => "violet",
            AccentPreset::Pink => "pink",
            AccentPreset::Red => "red",
        }
    }

    /// The preset a scheme is, if it is Rusty Teams or one of its presets.
    pub fn of(scheme: &ColorScheme) -> Option<AccentPreset> {
        AccentPreset::ALL
            .into_iter()
            .find(|preset| preset.scheme().id == scheme.id)
    }

    /// The scheme of this preset. `Rust` is Rusty Teams itself.
    pub fn scheme(self) -> &'static ColorScheme {
        static SCHEMES: OnceLock<Vec<ColorScheme>> = OnceLock::new();
        let schemes = SCHEMES.get_or_init(|| {
            DERIVED
                .iter()
                .map(|&(_, id, name, chroma, hue)| ColorScheme {
                    id,
                    name,
                    dark: derive(&RUSTY_TEAMS.dark, chroma, hue),
                    light: derive(&RUSTY_TEAMS.light, chroma, hue),
                    locked_shade: None,
                })
                .collect()
        });
        DERIVED
            .iter()
            .position(|(preset, ..)| *preset == self)
            .map_or(&RUSTY_TEAMS, |index| &schemes[index])
    }
}

/// The presets derived from Rusty Teams: scheme id, name, OKLCH chroma and hue of the accent.
const DERIVED: [(AccentPreset, &str, &str, f64, f64); 7] = [
    (
        AccentPreset::Amber,
        "rusty-teams-amber",
        "Rusty Teams Amber",
        0.16,
        75.,
    ),
    (
        AccentPreset::Emerald,
        "rusty-teams-emerald",
        "Rusty Teams Emerald",
        0.15,
        160.,
    ),
    (
        AccentPreset::Cyan,
        "rusty-teams-cyan",
        "Rusty Teams Cyan",
        0.12,
        215.,
    ),
    (
        AccentPreset::Blue,
        "rusty-teams-blue",
        "Rusty Teams Blue",
        0.16,
        255.,
    ),
    (
        AccentPreset::Violet,
        "rusty-teams-violet",
        "Rusty Teams Violet",
        0.17,
        295.,
    ),
    (
        AccentPreset::Pink,
        "rusty-teams-pink",
        "Rusty Teams Pink",
        0.17,
        350.,
    ),
    (
        AccentPreset::Red,
        "rusty-teams-red",
        "Rusty Teams Red",
        0.19,
        25.,
    ),
];

/// A solid accent and the label that stays readable on it, nudging the accent if neither
/// white nor near-black reaches AA.
fn accent_with_label(start: f64, chroma: f64, hue: f64, dark: bool) -> (u32, u32) {
    let step = if dark { 0.005 } else { -0.005 };
    let mut lightness = start;
    loop {
        let accent = oklch(lightness, chroma, hue);
        for label in [
            if dark { NEAR_BLACK } else { WHITE },
            if dark { WHITE } else { NEAR_BLACK },
        ] {
            if contrast(label, accent) >= AA {
                return (accent, label);
            }
        }
        lightness += step;
    }
}

fn derive(base: &Palette, chroma: f64, hue: f64) -> Palette {
    let dark = base.shade == Shade::Dark;
    let tone = |dark_value: f64, light_value: f64, share: f64| {
        oklch(
            if dark { dark_value } else { light_value },
            chroma * share,
            hue,
        )
    };
    let (accent, on_accent) = accent_with_label(if dark { 0.72 } else { 0.5 }, chroma, hue, dark);
    let bubble_own = tone(0.3, 0.93, if dark { 0.4 } else { 0.14 });
    let grounds = [
        base.background,
        base.surface,
        base.reply_surface,
        base.row_hover,
        base.surface_raised,
        base.popup,
        base.bubble_other,
        bubble_own,
    ];
    let readable_tone = |dark_value: f64, light_value: f64, share: f64, grounds: &[u32]| {
        let start = if dark { dark_value } else { light_value };
        readable(start, chroma * share, hue, grounds, AA, dark)
    };
    let accent_text = readable_tone(0.76, 0.48, 0.85, &grounds);
    let accent_soft = readable_tone(0.86, 0.42, 0.45, &grounds);
    let selection_alpha = if dark {
        DARK_SELECTION_ALPHA
    } else {
        LIGHT_SELECTION_ALPHA
    };
    Palette {
        accent,
        accent_text,
        accent_soft,
        accent_strong: tone(0.55, 0.44, 1.),
        on_accent,
        bubble_own,
        reaction_on_own: tone(0.37, 0.87, if dark { 0.4 } else { 0.2 }),
        mention_background: tone(0.27, 0.95, if dark { 0.25 } else { 0.1 }),
        mention_background_own: tone(0.24, 0.87, if dark { 0.4 } else { 0.2 }),
        own_meta: readable_tone(0.78, 0.42, 0.25, &[bubble_own]),
        own_read: readable_tone(0.86, 0.45, 0.6, &[bubble_own]),
        drop_background: accent << 8 | DROP_ALPHA,
        selection: accent << 8 | selection_alpha,
        rule_own: tone(0.4, 0.82, if dark { 0.4 } else { 0.25 }),
        toast_mention: tone(0.24, 0.95, if dark { 0.25 } else { 0.1 }),
        ..*base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_is_the_hand_tuned_scheme() {
        assert_eq!(AccentPreset::Rust.scheme(), &RUSTY_TEAMS);
        assert_eq!(AccentPreset::of(&RUSTY_TEAMS), Some(AccentPreset::Rust));
    }

    #[test]
    fn every_preset_is_its_own_scheme() {
        for preset in AccentPreset::ALL {
            assert_eq!(AccentPreset::of(preset.scheme()), Some(preset));
        }
        let ids: std::collections::HashSet<_> =
            AccentPreset::ALL.map(|preset| preset.scheme().id).into();
        assert_eq!(ids.len(), AccentPreset::ALL.len());
        assert_eq!(AccentPreset::of(&super::super::schemes::TEAMS), None);
    }

    #[test]
    fn every_preset_keeps_text_readable_in_both_modes() {
        for preset in AccentPreset::ALL {
            for shade in [Shade::Dark, Shade::Light] {
                let palette = preset.scheme().palette(shade);
                let chrome = [
                    palette.background,
                    palette.surface,
                    palette.reply_surface,
                    palette.row_hover,
                    palette.surface_raised,
                    palette.popup,
                    palette.bubble_other,
                    palette.bubble_own,
                ];
                for text in [palette.foreground, palette.text_soft, palette.accent_text] {
                    for ground in chrome {
                        assert!(
                            contrast(text, ground) >= AA,
                            "{preset:?} {shade:?}: #{text:06x} on #{ground:06x}"
                        );
                    }
                }
                assert!(
                    contrast(palette.on_accent, palette.accent) >= AA,
                    "{preset:?}"
                );
                assert!(
                    contrast(palette.text_faint, palette.bubble_own) >= 2.5,
                    "{preset:?} {shade:?}: text_faint on the own bubble"
                );
                for meta in [palette.own_meta, palette.own_read, palette.text_muted] {
                    assert!(
                        contrast(meta, palette.bubble_own) >= AA,
                        "{preset:?} {shade:?}: #{meta:06x} on the own bubble"
                    );
                }
            }
        }
    }

    #[test]
    fn presets_leave_surfaces_and_high_contrast_alone() {
        let blue = AccentPreset::Blue.scheme();
        assert_eq!(blue.dark.surface, RUSTY_TEAMS.dark.surface);
        assert_eq!(blue.dark.foreground, RUSTY_TEAMS.dark.foreground);
        assert_ne!(blue.dark.accent, RUSTY_TEAMS.dark.accent);
        assert_eq!(
            blue.palette(Shade::HighContrast),
            RUSTY_TEAMS.palette(Shade::HighContrast)
        );
    }
}
