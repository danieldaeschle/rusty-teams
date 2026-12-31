//! Color schemes read from the user's theme files in `~/.config/rusty-teams/themes`.
//!
//! A theme file is flat TOML with `key = "#rrggbb"` lines. The keys are named after what the
//! app uses them for, see `docs/decisions/0054-theme-files.md`:
//!
//! | Key | Meaning |
//! |---|---|
//! | `background` | Required. The main surface the chat sits on. |
//! | `foreground` | Required. The text color. |
//! | `accent` | Optional. Buttons, links, the own-message bubble. |
//! | `danger`, `success`, `warning` | Optional. Errors, presence and online marks, cautions. |
//! | `read_tick` | Optional. Color of the read (double tick) marks on own messages. Defaults to the accent text color. |
//! | `mode` | Optional. `"dark"` or `"light"`; guessed from `background` when missing. |
//! | `name` | Optional. The name shown in Settings; the file name when missing. |
//!
//! Every other palette role is derived from these and checked for contrast, so a theme with only
//! a handful of colors still renders every surface. Other sources (a desktop's own theme) can
//! build a [`ThemeSpec`] and hand it over as a [`ThemeSource`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::schemes::{ColorScheme, Palette, Shade, set_extra_schemes};

const USER_ID_PREFIX: &str = "custom-";
const THEMES_DIR_ENV: &str = "RUSTY_TEAMS_THEMES_DIR";
const WHITE: u32 = 0xffffff;
const BLACK: u32 = 0x000000;

/// A theme with an id and name. Equal sources build equal schemes, so reading the same sources
/// again changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSource {
    pub id: String,
    pub name: String,
    pub theme: ThemeSpec,
}

static INSTALLED: Mutex<Option<Vec<ThemeSource>>> = Mutex::new(None);

/// Where the user's own theme files live: `~/.config/rusty-teams/themes` on Linux.
pub fn themes_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(THEMES_DIR_ENV).filter(|path| !path.is_empty()) {
        return Some(PathBuf::from(path));
    }
    directories::BaseDirs::new().map(|base| base.config_dir().join("rusty-teams").join("themes"))
}

/// Reads the themes from adapters and the user's theme files. Slow enough (file system) to keep off the UI thread.
pub fn read_sources() -> Vec<ThemeSource> {
    let mut sources = Vec::new();
    sources.extend(super::omarchy::read());
    sources.extend(
        themes_dir()
            .map(|dir| user_sources(&dir))
            .unwrap_or_default(),
    );
    sources
}

/// Whether a saved scheme id is one a theme file or an adapter provides.
pub fn is_custom_id(id: &str) -> bool {
    id.starts_with(USER_ID_PREFIX) || super::omarchy::owns_id(id)
}

/// The folders to watch for theme changes: the themes folder, or the closest parent of it that
/// exists while the folder itself does not.
pub fn watch_targets() -> Vec<PathBuf> {
    themes_dir()
        .and_then(|dir| {
            dir.ancestors()
                .find(|path| path.is_dir())
                .map(Path::to_owned)
        })
        .into_iter()
        .chain(super::omarchy::watch_targets())
        .collect()
}

/// Replaces the custom schemes when `sources` differ from the installed ones. Returns whether
/// anything changed.
pub fn apply_sources(sources: Vec<ThemeSource>) -> bool {
    install(sources)
}

fn install(sources: Vec<ThemeSource>) -> bool {
    let mut installed = INSTALLED.lock().unwrap_or_else(PoisonError::into_inner);
    if installed.as_deref().unwrap_or_default() == sources.as_slice() {
        return false;
    }
    // Schemes live for the whole run (`&'static`); a theme switch leaks a few hundred bytes.
    let schemes = sources
        .iter()
        .map(scheme_from_source)
        .map(|scheme| &*Box::leak(Box::new(scheme)))
        .collect();
    set_extra_schemes(schemes);
    *installed = Some(sources);
    true
}

/// Every `*.toml` in `dir`, in file name order. A file that cannot be read is skipped.
pub fn user_sources(dir: &Path) -> Vec<ThemeSource> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "toml"))
        .collect();
    paths.sort();
    let mut taken = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?;
            let slug = slug(stem);
            if slug.is_empty() {
                return None;
            }
            // `Foo.toml` and `foo_.toml` share a slug; the later file is skipped, not shadowed.
            if !taken.insert(slug.clone()) {
                return None;
            }
            let text = std::fs::read_to_string(&path).ok()?;
            let mut values = parse_flat(&text);
            let theme = ThemeSpec::from_values(&values)?;
            let name = values
                .remove("name")
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| prettify(stem));
            Some(ThemeSource {
                id: format!("{USER_ID_PREFIX}{slug}"),
                name,
                theme,
            })
        })
        .collect()
}

fn slug(stem: &str) -> String {
    stem.chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

/// `tokyo-night` and `tokyo_night` become `Tokyo Night`.
fn prettify(stem: &str) -> String {
    stem.split(['-', '_', ' '])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn scheme_from_source(source: &ThemeSource) -> ColorScheme {
    let palette = source.theme.palette();
    let shade = palette.shade;
    ColorScheme {
        id: leak(source.id.clone()),
        name: leak(source.name.clone()),
        dark: source.theme.palette(),
        light: palette,
        locked_shade: Some(shade),
    }
}

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// `key = "value"` lines up to the first `[table]`. Unquoted and single-quoted values and
/// trailing `#` comments are accepted.
pub(super) fn parse_flat(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || key.starts_with('#') {
            continue;
        }
        values.insert(key.to_owned(), unquote(value.trim()));
    }
    values
}

fn unquote(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(quote @ ('"' | '\'')) => chars.take_while(|c| *c != quote).collect(),
        _ => value
            .split_once(" #")
            .map_or(value, |(value, _)| value)
            .trim()
            .to_owned(),
    }
}

pub(super) fn parse_hex(value: &str) -> Option<u32> {
    let digits = value
        .trim()
        .trim_start_matches('#')
        .trim_start_matches("0x");
    match digits.len() {
        6 => u32::from_str_radix(digits, 16).ok(),
        3 => {
            let short = u32::from_str_radix(digits, 16).ok()?;
            let expand = |shift: u32| ((short >> shift) & 0xf) * 0x11;
            Some(expand(8) << 16 | expand(4) << 8 | expand(0))
        }
        _ => None,
    }
}

/// The colors a theme file sets. Built from a file here, or by another source such as a desktop
/// adapter, and turned into a full palette by [`ThemeSpec::palette`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeSpec {
    pub dark: bool,
    pub background: u32,
    pub foreground: u32,
    pub accent: Option<u32>,
    pub danger: Option<u32>,
    pub success: Option<u32>,
    pub warning: Option<u32>,
    pub read_tick: Option<u32>,
}

impl ThemeSpec {
    /// Reads the keys of a theme file. `None` without a usable `background` and `foreground`.
    pub fn parse(text: &str) -> Option<ThemeSpec> {
        Self::from_values(&parse_flat(text))
    }

    fn from_values(values: &HashMap<String, String>) -> Option<ThemeSpec> {
        let color = |key: &str| values.get(key).and_then(|value| parse_hex(value));
        let background = color("background")?;
        let foreground = color("foreground")?;
        let dark = match values
            .get("mode")
            .map(|mode| mode.trim().to_ascii_lowercase())
        {
            Some(mode) if mode == "light" => false,
            Some(mode) if mode == "dark" => true,
            _ => is_dark(background),
        };
        Some(ThemeSpec {
            dark,
            background,
            foreground,
            accent: color("accent"),
            danger: color("danger"),
            success: color("success"),
            warning: color("warning"),
            read_tick: color("read_tick"),
        })
    }

    pub fn palette(&self) -> Palette {
        let dark = self.dark;
        let (shade, extreme, base) = if dark {
            (Shade::Dark, WHITE, super::schemes::DARK_BASE)
        } else {
            (Shade::Light, BLACK, super::schemes::LIGHT_BASE)
        };
        let (background, foreground) = (self.background, self.foreground);
        let accent = self
            .accent
            .unwrap_or(if dark { 0xce6a3b } else { 0xb4501f });
        let toward_text = |t: f64| mix(background, foreground, t);
        let pick = |dark_value: f64, light_value: f64| if dark { dark_value } else { light_value };

        let ground = if dark {
            mix(background, BLACK, 0.35)
        } else {
            toward_text(0.07)
        };
        let surface = background;
        let reply_surface = if dark {
            toward_text(0.03)
        } else {
            mix(background, WHITE, 0.4)
        };
        let row_hover = toward_text(pick(0.05, 0.04));
        let surface_raised = if dark {
            toward_text(0.08)
        } else {
            mix(background, WHITE, 0.6)
        };
        let popup = if dark {
            toward_text(0.12)
        } else {
            surface_raised
        };
        let popup_hover = toward_text(pick(0.17, 0.06));
        let popup_nested = if dark {
            toward_text(0.16)
        } else {
            surface_raised
        };
        let popup_nested_hover = toward_text(pick(0.21, 0.09));
        let border = toward_text(pick(0.10, 0.12));
        let border_strong = toward_text(pick(0.20, 0.22));

        let tint = |t: f64| mix(background, accent, t);
        let bubble_own = tint(pick(0.28, 0.16));
        let bubble_other = surface_raised;
        let grounds = [
            ground,
            surface,
            reply_surface,
            row_hover,
            surface_raised,
            popup,
            bubble_other,
            bubble_own,
        ];
        let readable =
            |color: u32, minimum: f64| ensure_contrast(color, &grounds, extreme, minimum);

        let text = readable(foreground, 4.5);
        let accent_text = readable(accent, 3.);
        let red = self
            .danger
            .unwrap_or(if dark { 0xef4444 } else { 0xc81e1e });
        let mention_background = tint(pick(0.2, 0.12));
        let on_accent = if contrast(WHITE, accent) >= contrast(BLACK, accent) {
            WHITE
        } else {
            BLACK
        };
        let alpha = |color: u32, alpha: u32| color << 8 | alpha;

        Palette {
            shade,
            background: ground,
            surface,
            surface_raised,
            row_hover,
            popup,
            popup_hover,
            popup_nested,
            popup_nested_hover,
            reply_surface,
            border,
            border_strong,
            foreground: text,
            text_strong: readable(mix(text, background, 0.05), 4.5),
            text_soft: readable(mix(text, background, 0.14), 4.5),
            text_muted: readable(mix(text, background, 0.35), 3.),
            text_faint: readable(mix(text, background, 0.48), 2.5),
            accent,
            accent_text,
            accent_soft: mix(accent, extreme, 0.5),
            accent_strong: mix(accent, BLACK, pick(0.3, 0.2)),
            on_accent,
            bubble_own,
            bubble_other,
            reaction_on_own: tint(pick(0.4, 0.28)),
            mention_background,
            mention_background_own: tint(pick(0.32, 0.24)),
            own_meta: ensure_contrast(mix(text, accent, 0.3), &[bubble_own], extreme, 3.),
            own_read: match self.read_tick {
                Some(tick) => readable(tick, 3.),
                None => accent_text,
            },
            drop_background: alpha(accent, 0x14),
            selection: alpha(accent, if dark { 0x66 } else { 0x40 }),
            rule_own: tint(pick(0.5, 0.35)),
            badge_muted: border_strong,
            toast_mention: mention_background,
            green: self
                .success
                .unwrap_or(if dark { 0x22c55e } else { 0x16a34a }),
            red,
            red_soft: readable(mix(red, extreme, 0.25), 3.),
            red_tint: readable(mix(red, extreme, 0.5), 3.),
            amber: self
                .warning
                .unwrap_or(if dark { 0xfbbf24 } else { 0xc27c0e }),
            close_button_hover: 0xc42b1c,
            close_button_pressed: 0xb5271a,
            ..base
        }
    }
}

fn channels(hex: u32) -> [f64; 3] {
    [16, 8, 0].map(|shift| f64::from((hex >> shift) & 0xff))
}

/// Linear blend in sRGB: `0.` is `from`, `1.` is `to`.
fn mix(from: u32, to: u32, t: f64) -> u32 {
    let [a, b] = [channels(from), channels(to)];
    (0..3).fold(0, |color, i| {
        let value = (a[i] + (b[i] - a[i]) * t).round().clamp(0., 255.) as u32;
        color << 8 | value
    })
}

/// Whether a background of this color reads as a dark theme.
pub fn is_dark(background: u32) -> bool {
    contrast(WHITE, background) >= contrast(BLACK, background)
}

fn luminance(hex: u32) -> f64 {
    let linear = |value: f64| {
        let value = value / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let [red, green, blue] = channels(hex).map(linear);
    0.2126 * red + 0.7152 * green + 0.0722 * blue
}

fn contrast(first: u32, second: u32) -> f64 {
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// Moves `color` toward `toward` until it reads on every ground, or reaches `toward`.
fn ensure_contrast(color: u32, grounds: &[u32], toward: u32, minimum: f64) -> u32 {
    const STEPS: u32 = 20;
    (0..=STEPS)
        .map(|step| mix(color, toward, f64::from(step) / f64::from(STEPS)))
        .find(|candidate| {
            grounds
                .iter()
                .all(|ground| contrast(*candidate, *ground) >= minimum)
        })
        .unwrap_or(toward)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str, name: &str, text: &str) -> ThemeSource {
        ThemeSource {
            id: id.to_owned(),
            name: name.to_owned(),
            theme: ThemeSpec::parse(text).expect("sample theme"),
        }
    }

    const ONE_DARK: &str = r##"
accent = "#61afef"
background = "#282c34"
foreground = "#abb2bf"
danger = "#e06c75"
warning = "#e5c07b"
success = "#98c379"
mode = "dark"
unknown_key = "ignored"
"##;
    const CATPPUCCIN_LATTE: &str = r##"
mode = "light"
accent = "#1e66f5"
background = "#eff1f5"
foreground = "#4c4f69"
danger = "#d20f39"
warning = "#df8e1d"
success = "#40a02b"
"##;
    const WHITE_THEME: &str = r##"
mode = "light"
accent = "#6e6e6e"
background = "#ffffff"
foreground = "#000000"
danger = "#2a2a2a"
"##;
    const VANTABLACK: &str = r##"
mode = "dark"
accent = "#8d8d8d"
background = "#000000"
foreground = "#ffffff"
"##;
    const LOW_CONTRAST: &str = r##"
background = "#303030"
foreground = "#4a4a4a"
accent = "#404040"
"##;
    const SAMPLES: [&str; 5] = [
        ONE_DARK,
        CATPPUCCIN_LATTE,
        WHITE_THEME,
        VANTABLACK,
        LOW_CONTRAST,
    ];

    fn palette(text: &str) -> Palette {
        ThemeSpec::parse(text).expect("sample theme").palette()
    }

    #[test]
    fn flat_toml_ignores_comments_quotes_and_tables() {
        let values = parse_flat(
            "# a comment\nname = \"My Theme\"  # trailing\nbackground = '#101010'\nraw = #fff # c\n[extra]\nlate = \"x\"",
        );
        assert_eq!(values["name"], "My Theme");
        assert_eq!(values["background"], "#101010");
        assert_eq!(values["raw"], "#fff");
        assert!(!values.contains_key("late"));
    }

    #[test]
    fn hex_accepts_short_and_prefixed_forms() {
        assert_eq!(parse_hex("#1e66f5"), Some(0x1e66f5));
        assert_eq!(parse_hex("1e66f5"), Some(0x1e66f5));
        assert_eq!(parse_hex("0x1e66f5"), Some(0x1e66f5));
        assert_eq!(parse_hex("#fa0"), Some(0xffaa00));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("red"), None);
    }

    #[test]
    fn files_that_share_a_slug_get_one_entry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("my theme.toml"), ONE_DARK).unwrap();
        std::fs::write(dir.path().join("my_theme.toml"), CATPPUCCIN_LATTE).unwrap();
        let sources = user_sources(dir.path());
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].id, "custom-my-theme");
    }

    #[test]
    fn a_mid_grey_background_gets_the_shade_with_more_contrast() {
        assert!(!is_dark(0xa0a0a0));
        assert!(is_dark(0x606060));
    }

    #[test]
    fn a_theme_needs_a_background_and_a_foreground() {
        assert!(ThemeSpec::parse("foreground = \"#ffffff\"").is_none());
        assert!(ThemeSpec::parse("background = \"#000000\"").is_none());
        assert!(ThemeSpec::parse("background = \"nope\"\nforeground = \"#fff\"").is_none());
        assert!(ThemeSpec::parse("background = \"#000\"\nforeground = \"#fff\"").is_some());
    }

    #[test]
    fn mode_is_read_or_guessed_from_the_background() {
        assert_eq!(palette(ONE_DARK).shade, Shade::Dark);
        assert_eq!(palette(CATPPUCCIN_LATTE).shade, Shade::Light);
        let guessed = "background = \"#f0f0f0\"\nforeground = \"#101010\"";
        assert_eq!(palette(guessed).shade, Shade::Light);
        let forced = "mode = \"dark\"\nbackground = \"#f0f0f0\"\nforeground = \"#101010\"";
        assert_eq!(palette(forced).shade, Shade::Dark);
    }

    #[test]
    fn a_derived_scheme_is_locked_to_its_own_shade() {
        let source = source("custom-latte", "Latte", CATPPUCCIN_LATTE);
        let scheme = scheme_from_source(&source);
        assert_eq!(scheme.effective_shade(Shade::Dark), Shade::Light);
        assert_eq!(
            scheme.palette(Shade::Dark).background,
            scheme.light.background
        );
        assert_eq!(
            scheme.effective_shade(Shade::HighContrast),
            Shade::HighContrast
        );
    }

    #[test]
    fn text_stays_readable_on_every_surface_of_every_derived_palette() {
        for (index, sample) in SAMPLES.iter().enumerate() {
            let palette = palette(sample);
            let grounds = [
                palette.background,
                palette.surface,
                palette.reply_surface,
                palette.row_hover,
                palette.surface_raised,
                palette.popup,
                palette.bubble_other,
                palette.bubble_own,
            ];
            let checks = [
                ("foreground", palette.foreground, 4.5),
                ("text_soft", palette.text_soft, 4.5),
                ("text_muted", palette.text_muted, 3.),
                ("text_faint", palette.text_faint, 2.5),
                ("accent_text", palette.accent_text, 3.),
            ];
            for (name, text, minimum) in checks {
                for ground in grounds {
                    let ratio = contrast(text, ground);
                    assert!(
                        ratio >= minimum,
                        "sample {index}: {name} #{text:06x} on #{ground:06x} is {ratio:.2}"
                    );
                }
            }
            assert!(
                contrast(palette.on_accent, palette.accent) >= 4.5,
                "sample {index}: on_accent"
            );
            assert!(
                contrast(palette.own_meta, palette.bubble_own) >= 3.,
                "sample {index}: own_meta"
            );
        }
    }

    #[test]
    fn dark_surfaces_lift_toward_the_foreground() {
        let palette = palette(ONE_DARK);
        let layers = [
            palette.background,
            palette.surface,
            palette.reply_surface,
            palette.row_hover,
            palette.surface_raised,
            palette.popup,
            palette.popup_hover,
        ];
        assert!(
            layers.windows(2).all(|pair| pair[0] < pair[1]),
            "{layers:x?}"
        );
        assert!(palette.popup_nested_hover > palette.popup_nested);
    }

    #[test]
    fn missing_colors_fall_back_to_the_app_defaults() {
        let palette = palette(LOW_CONTRAST);
        assert_eq!(palette.green, 0x22c55e);
        assert_eq!(palette.red, 0xef4444);
        let with_accent = palette_with("accent = \"#112233\"");
        assert_eq!(with_accent.accent, 0x112233);
        let with_status = palette_with(
            "danger = \"#aa0000\"\nsuccess = \"#00aa00\"\nwarning = \"#aaaa00\"\nred = \"#123456\"",
        );
        assert_eq!(
            (with_status.red, with_status.green, with_status.amber),
            (0xaa0000, 0x00aa00, 0xaaaa00)
        );
        // Another format's key names are not read as ours.
        assert_eq!(
            palette_with("blue = \"#112233\"").accent,
            palette_with("").accent
        );
    }

    #[test]
    fn read_tick_defaults_to_the_accent_text_color() {
        let without = palette_with("");
        let with_accent = palette_with("accent = \"#112233\"");
        assert_eq!(without.own_read, without.accent_text);
        assert_eq!(with_accent.own_read, with_accent.accent_text);
    }

    #[test]
    fn read_tick_overrides_the_own_read_color_when_present() {
        let with_tick = palette_with("read_tick = \"#00ff00\"");
        assert_eq!(with_tick.own_read, 0x00ff00);
        // Without the key the accent text color is used, so the tick differs.
        let without = palette_with("accent = \"#112233\"");
        assert_ne!(with_tick.own_read, without.own_read);
    }

    #[test]
    fn read_tick_is_pushed_toward_a_readable_color() {
        // A tick color with no contrast on the bubbles is adjusted like the text roles.
        let low = palette_with("read_tick = \"#202020\"");
        let grounds = [
            low.bubble_own,
            low.bubble_other,
            low.surface,
            low.background,
        ];
        for ground in grounds {
            assert!(contrast(low.own_read, ground) >= 3.0);
        }
    }

    fn palette_with(extra: &str) -> Palette {
        palette(&format!(
            "background = \"#202020\"\nforeground = \"#e0e0e0\"\n{extra}"
        ))
    }

    #[test]
    fn user_themes_are_found_by_file_name_with_their_own_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sunset_glow.toml"), ONE_DARK).unwrap();
        std::fs::write(
            dir.path().join("Named.toml"),
            format!("name = \"Fancy\"\n{CATPPUCCIN_LATTE}"),
        )
        .unwrap();
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
        let sources = user_sources(dir.path());
        let found: Vec<_> = sources
            .iter()
            .map(|source| (source.id.as_str(), source.name.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("custom-named", "Fancy"),
                ("custom-sunset-glow", "Sunset Glow")
            ]
        );
        assert!(user_sources(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn installing_the_same_sources_twice_changes_nothing_and_built_ins_stay_put() {
        let installed = |text: &str| source("custom-install-test", "Install test", text);
        install(vec![installed(ONE_DARK)]);
        let first = super::super::scheme_by_id("custom-install-test").unwrap();
        assert!(!install(vec![installed(ONE_DARK)]));
        assert!(std::ptr::eq(
            first,
            super::super::scheme_by_id("custom-install-test").unwrap()
        ));
        assert!(install(vec![installed(CATPPUCCIN_LATTE)]));
        let second = super::super::scheme_by_id("custom-install-test").unwrap();
        assert_eq!(second.locked_shade, Some(Shade::Light));
        install(Vec::new());
        assert!(super::super::scheme_by_id("custom-install-test").is_none());

        let shadow = source("teams", "Fake", ONE_DARK);
        install(vec![shadow]);
        assert_eq!(super::super::scheme_by_id("teams").unwrap().name, "Teams");
        install(Vec::new());
    }
}
