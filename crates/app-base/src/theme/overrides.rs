use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use super::schemes::{self, Palette, Shade};

const FILE_NAME: &str = "theme.toml";

static OVERRIDES: OnceLock<RwLock<ThemeOverrides>> = OnceLock::new();

fn store() -> &'static RwLock<ThemeOverrides> {
    OVERRIDES.get_or_init(|| RwLock::new(ThemeOverrides::default()))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeOverrides {
    all: HashMap<String, u32>,
    dark: HashMap<String, u32>,
    light: HashMap<String, u32>,
    high_contrast: HashMap<String, u32>,
}

#[derive(Clone, Copy)]
enum Section {
    All,
    Dark,
    Light,
    HighContrast,
}

pub fn config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("rustyteams").join(FILE_NAME));
        }
    }
    directories::BaseDirs::new().map(|dirs| dirs.config_dir().join("rustyteams").join(FILE_NAME))
}

pub fn reload_overrides() -> Result<Option<PathBuf>, String> {
    let Some(path) = config_path() else {
        *store().write().expect("theme overrides lock") = ThemeOverrides::default();
        return Ok(None);
    };
    if !path.exists() {
        *store().write().expect("theme overrides lock") = ThemeOverrides::default();
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let parsed = parse(&text);
    *store().write().expect("theme overrides lock") = parsed;
    Ok(Some(path))
}

fn format_palette_section(header: &str, p: &Palette) -> String {
    format!(
        "[{header}]\n\
         # background = \"#{:06X}\"\n\
         # surface = \"#{:06X}\"\n\
         # surface_raised = \"#{:06X}\"\n\
         # row_hover = \"#{:06X}\"\n\
         # popup = \"#{:06X}\"\n\
         # popup_hover = \"#{:06X}\"\n\
         # reply_surface = \"#{:06X}\"\n\
         # border = \"#{:06X}\"\n\
         # border_strong = \"#{:06X}\"\n\
         # foreground = \"#{:06X}\"\n\
         # text_strong = \"#{:06X}\"\n\
         # text_soft = \"#{:06X}\"\n\
         # text_muted = \"#{:06X}\"\n\
         # text_faint = \"#{:06X}\"\n\
         # accent = \"#{:06X}\"\n\
         # accent_text = \"#{:06X}\"\n\
         # accent_soft = \"#{:06X}\"\n\
         # accent_strong = \"#{:06X}\"\n\
         # on_accent = \"#{:06X}\"\n\
         # bubble_own = \"#{:06X}\"\n\
         # bubble_other = \"#{:06X}\"\n\
         # green = \"#{:06X}\"\n\
         # red = \"#{:06X}\"\n\
         # amber = \"#{:06X}\"\n\
         # join_button_bg = \"#{:06X}\"\n\
         # join_button_fg = \"#{:06X}\"\n",
        p.background,
        p.surface,
        p.surface_raised,
        p.row_hover,
        p.popup,
        p.popup_hover,
        p.reply_surface,
        p.border,
        p.border_strong,
        p.foreground,
        p.text_strong,
        p.text_soft,
        p.text_muted,
        p.text_faint,
        p.accent,
        p.accent_text,
        p.accent_soft,
        p.accent_strong,
        p.on_accent,
        p.bubble_own,
        p.bubble_other,
        p.green,
        p.red,
        p.amber,
        p.join_button_bg,
        p.join_button_fg,
    )
}

pub fn sample_config() -> String {
    let scheme = schemes::default_scheme();
    format!(
        "# Rusty Teams theme overrides\n\
         # Uncomment any key to override the active color scheme.\n\
         # Hex formats accepted: \"#RRGGBB\", #RRGGBB, 0xRRGGBB\n\
         # After editing, click Reload in Settings -> Appearance -> Custom theme file.\n\n\
         {}\n\
         {}",
        format_palette_section("dark", scheme.palette(Shade::Dark)),
        format_palette_section("light", scheme.palette(Shade::Light)),
    )
}

pub fn write_sample_config() -> Result<PathBuf, String> {
    let path = config_path().ok_or_else(|| "could not determine config directory".to_owned())?;
    if path.exists() {
        return Err(format!(
            "{} already exists; remove or move it first to regenerate",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    fs::write(&path, sample_config()).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(path)
}

pub fn active_palette() -> Palette {
    let base = *schemes::active_palette();
    let guard = store().read().expect("theme overrides lock");
    guard.apply(&base)
}

fn parse_hex_color(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim();
    let digits = unquoted
        .strip_prefix('#')
        .or_else(|| unquoted.strip_prefix("0x"))
        .or_else(|| unquoted.strip_prefix("0X"))
        .unwrap_or(unquoted);
    if digits.len() != 6 && digits.len() != 8 {
        return None;
    }
    u32::from_str_radix(digits, 16).ok()
}

fn strip_inline_comment(value: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    for (idx, ch) in value.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => {
                // Allow bare `#RRGGBB` at the start of the value; treat later `#` as comment.
                if !value[..idx].trim().is_empty() {
                    return value[..idx].trim();
                }
            }
            _ => {}
        }
    }
    value.trim()
}

pub fn parse(text: &str) -> ThemeOverrides {
    let mut overrides = ThemeOverrides::default();
    let mut section = Section::All;
    for (line_no, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = match header.trim().to_ascii_lowercase().as_str() {
                "dark" => Section::Dark,
                "light" => Section::Light,
                "high_contrast" | "high-contrast" | "contrast" => Section::HighContrast,
                "all" | "common" => Section::All,
                other => {
                    log::warn!("theme.toml:{}: unknown section [{other}]", line_no + 1);
                    continue;
                }
            };
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else {
            log::warn!("theme.toml:{}: expected key = value", line_no + 1);
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let cleaned = strip_inline_comment(raw_value);
        let Some(hex) = parse_hex_color(cleaned) else {
            log::warn!(
                "theme.toml:{}: invalid hex color for `{key}`: {cleaned}",
                line_no + 1
            );
            continue;
        };
        let target = match section {
            Section::All => &mut overrides.all,
            Section::Dark => &mut overrides.dark,
            Section::Light => &mut overrides.light,
            Section::HighContrast => &mut overrides.high_contrast,
        };
        target.insert(key, hex);
    }
    overrides
}

impl ThemeOverrides {
    pub fn apply(&self, base: &Palette) -> Palette {
        let mut out = *base;
        apply_map(&mut out, &self.all);
        let shade_map = match base.shade {
            Shade::Dark => &self.dark,
            Shade::Light => &self.light,
            Shade::HighContrast => &self.high_contrast,
        };
        apply_map(&mut out, shade_map);
        out
    }
}

fn apply_map(palette: &mut Palette, map: &HashMap<String, u32>) {
    for (key, &value) in map {
        match key.as_str() {
            "background" => palette.background = value,
            "surface" => palette.surface = value,
            "surface_raised" => palette.surface_raised = value,
            "row_hover" => palette.row_hover = value,
            "popup" => palette.popup = value,
            "popup_hover" => palette.popup_hover = value,
            "popup_nested" => palette.popup_nested = value,
            "popup_nested_hover" => palette.popup_nested_hover = value,
            "reply_surface" => palette.reply_surface = value,
            "border" => palette.border = value,
            "border_strong" => palette.border_strong = value,
            "foreground" => palette.foreground = value,
            "text_strong" => palette.text_strong = value,
            "text_soft" => palette.text_soft = value,
            "text_muted" => palette.text_muted = value,
            "text_faint" => palette.text_faint = value,
            "accent" => palette.accent = value,
            "accent_text" => palette.accent_text = value,
            "accent_soft" => palette.accent_soft = value,
            "accent_strong" => palette.accent_strong = value,
            "on_accent" => palette.on_accent = value,
            "bubble_own" => palette.bubble_own = value,
            "bubble_other" => palette.bubble_other = value,
            "reaction_on_own" => palette.reaction_on_own = value,
            "mention_background" => palette.mention_background = value,
            "mention_background_own" => palette.mention_background_own = value,
            "own_meta" => palette.own_meta = value,
            "own_read" => palette.own_read = value,
            "drop_background" => palette.drop_background = value,
            "selection" => palette.selection = value,
            "rule_own" => palette.rule_own = value,
            "badge_muted" => palette.badge_muted = value,
            "toast_mention" => palette.toast_mention = value,
            "green" => palette.green = value,
            "red" => palette.red = value,
            "red_soft" => palette.red_soft = value,
            "red_tint" => palette.red_tint = value,
            "amber" => palette.amber = value,
            "out_of_office" => palette.out_of_office = value,
            "close_button_hover" => palette.close_button_hover = value,
            "close_button_pressed" => palette.close_button_pressed = value,
            "meeting_avatar" => palette.meeting_avatar = value,
            "bot_avatar" => palette.bot_avatar = value,
            "code_surface" => palette.code_surface = value,
            "code_header_border" => palette.code_header_border = value,
            "inline_code_fill" => palette.inline_code_fill = value,
            "inline_code_fill_own" => palette.inline_code_fill_own = value,
            "quote_fill" => palette.quote_fill = value,
            "inline_code_border" => palette.inline_code_border = value,
            "code_frame" => palette.code_frame = value,
            "table_header" => palette.table_header = value,
            "join_button_bg" => palette.join_button_bg = value,
            "join_button_fg" => palette.join_button_fg = value,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sections_comments_and_hex_formats() {
        let input = r##"
            # top-level applies to all shades
            accent = "#1E5EFF" # electric cobalt

            [dark]
            background = 0x101216
            green = '#22c55e'
            join_button_bg = "#334155"
            join_button_fg = "#f8fafc"
            bad = "not-a-color"

            [light]
            background = #f8fafc
        "##;
        let parsed = parse(input);
        let dark_base = schemes::default_scheme().palette(Shade::Dark);
        let dark = parsed.apply(dark_base);
        assert_eq!(dark.accent, 0x1E5EFF);
        assert_eq!(dark.background, 0x101216);
        assert_eq!(dark.green, 0x22c55e);
        assert_eq!(dark.join_button_bg, 0x334155);
        assert_eq!(dark.join_button_fg, 0xf8fafc);

        let light_base = schemes::default_scheme().palette(Shade::Light);
        let light = parsed.apply(light_base);
        assert_eq!(light.accent, 0x1E5EFF);
        assert_eq!(light.background, 0xf8fafc);
    }
}
