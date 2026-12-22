use std::borrow::Cow;
use std::sync::{OnceLock, RwLock};

use gpui_kit::component::elevation::{self, Elevation, ElevationTokens};
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

mod accent;
mod color_math;
pub mod custom;
mod omarchy;
mod schemes;
mod type_scale;
pub mod watch;

pub use accent::AccentPreset;
pub use schemes::{
    ColorScheme, HIGH_CONTRAST, Palette, SCHEMES, Shade, activate_scheme,
    active_palette as palette, active_scheme as scheme, active_shade as shade, default_scheme,
    palettes, scheme_by_id, schemes, set_active_scheme, set_active_shade, set_thread_scheme,
    set_thread_shade,
};

pub use type_scale::{text_body, text_caption, text_heading, text_label, text_small, text_title};

const FONT_FAMILY: &str = "Google Sans Flex";
const MONO_FAMILIES: [&str; 2] = ["Cascadia Code", "Consolas"];
const BASE_FONT_SIZE: f32 = 14.;
const FONT_FILES: [&[u8]; 4] = [
    include_bytes!("../../../app/assets/fonts/GoogleSansFlex-Regular.ttf"),
    include_bytes!("../../../app/assets/fonts/GoogleSansFlex-SemiBold.ttf"),
    include_bytes!("../../../app/assets/fonts/GoogleSansFlex-Bold.ttf"),
    include_bytes!("../../../app/assets/fonts/GoogleSansFlex-Italic.ttf"),
];

/// Family used for emoji glyphs. On Linux this is the bundled CBDT face.
#[cfg(target_os = "windows")]
pub const EMOJI_FONT_FAMILY: &str = "Segoe UI Emoji";
#[cfg(target_os = "macos")]
pub const EMOJI_FONT_FAMILY: &str = "Apple Color Emoji";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub const EMOJI_FONT_FAMILY: &str = "Noto Color Emoji";

#[cfg(target_os = "linux")]
const PLATFORM_FONT_FILES: [&[u8]; 1] = [include_bytes!(
    "../../../app/assets/fonts/NotoColorEmoji.ttf"
)];
#[cfg(not(target_os = "linux"))]
const PLATFORM_FONT_FILES: [&[u8]; 0] = [];

/// Families picked from the desktop. `None` keeps the bundled font.
static SYSTEM_FAMILIES: RwLock<Option<SystemFamilies>> = RwLock::new(None);

#[derive(Clone)]
struct SystemFamilies {
    ui: Option<SharedString>,
    mono: Option<SharedString>,
}

/// Use the desktop's fonts, or the bundled ones for `None`. A family the text system
/// does not know is ignored so a stale name never leaves the UI without a font.
pub fn use_system_fonts(fonts: Option<crate::system_font::SystemFonts>, cx: &App) {
    let installed = cx.text_system().all_font_names();
    let known = |name: Option<String>| {
        name.filter(|name| installed.iter().any(|family| family == name))
            .map(SharedString::from)
    };
    let families = fonts.map(|fonts| SystemFamilies {
        ui: known(fonts.ui),
        mono: known(fonts.mono),
    });
    *SYSTEM_FAMILIES
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = families;
}

fn system_families() -> Option<SystemFamilies> {
    SYSTEM_FAMILIES
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

const WHITE: u32 = 0xffffff;
const CLOSE_BUTTON_ICON: u32 = 0xffffff;

pub fn color(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn color_with_alpha(hex: u32) -> Hsla {
    rgba(hex).into()
}

/// The fonts picked in Settings, and the interface font in use after checking it is installed.
static CHOSEN_FONTS: RwLock<(Option<SharedString>, Option<SharedString>)> =
    RwLock::new((None, None));
static UI_FONT: RwLock<Option<SharedString>> = RwLock::new(None);
/// The code font the theme starts with, kept so the default can come back after another choice.
static STARTING_MONO: OnceLock<SharedString> = OnceLock::new();

/// Sets the installed fonts to use for the interface and for code. `None` keeps the default.
pub fn set_chosen_fonts(ui: Option<SharedString>, code: Option<SharedString>) {
    *CHOSEN_FONTS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = (ui, code);
}

/// The installed font families people can choose from.
pub fn installed_fonts(cx: &App) -> Vec<SharedString> {
    let mut names = cx.text_system().all_font_names();
    names.retain(|name| !name.starts_with('.'));
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    names.into_iter().map(SharedString::from).collect()
}

pub fn load_fonts(cx: &mut App) {
    let fonts = FONT_FILES
        .iter()
        .chain(PLATFORM_FONT_FILES.iter())
        .map(|bytes| Cow::Borrowed(*bytes))
        .collect();
    let _ = cx.text_system().add_fonts(fonts);
}

pub fn apply(cx: &mut App) {
    let installed = cx.text_system().all_font_names();
    let is_installed = |family: &SharedString| installed.iter().any(|name| name == family.as_ref());
    let (chosen_ui, chosen_code) = CHOSEN_FONTS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let system = system_families();
    let ui_font = chosen_ui
        .filter(is_installed)
        .or_else(|| system.as_ref().and_then(|families| families.ui.clone()))
        .unwrap_or_else(|| FONT_FAMILY.into());
    *UI_FONT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ui_font.clone());
    let mono = chosen_code
        .filter(is_installed)
        .or_else(|| system.and_then(|families| families.mono))
        .or_else(|| {
            MONO_FAMILIES
                .iter()
                .find(|family| installed.iter().any(|name| name == *family))
                .map(|family| SharedString::from(*family))
        });
    let mode = if palette().shade.is_dark() {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);
    let starting_mono = STARTING_MONO.get_or_init(|| Theme::global(cx).mono_font_family.clone());
    let mono = mono.unwrap_or_else(|| starting_mono.clone());
    Theme::update(cx, |theme| {
        theme.font_family = ui_font;
        theme.font_size = px(BASE_FONT_SIZE);
        theme.mono_font_family = mono;
        theme.radius_lg = px(10.);
        let colors = &mut theme.colors;
        colors.background = color(palette().background);
        colors.foreground = color(palette().foreground);
        colors.border = color(palette().border);
        colors.muted = color(palette().border);
        colors.muted_foreground = color(palette().text_muted);
        colors.sidebar = color(palette().surface);
        colors.sidebar_foreground = color(palette().foreground);
        colors.sidebar_border = color(palette().border);
        colors.sidebar_accent = color(palette().popup_hover);
        colors.sidebar_accent_foreground = color(palette().foreground);
        colors.sidebar_primary = color(palette().accent);
        colors.popover = color(palette().popup);
        colors.popover_foreground = color(palette().foreground);
        colors.accent = color(palette().surface_raised);
        colors.accent_foreground = color(palette().foreground);
        colors.secondary = color(palette().surface_raised);
        colors.secondary_hover = color(palette().border_strong);
        colors.secondary_active = color(palette().border_strong);
        colors.secondary_foreground = color(palette().foreground);
        colors.primary = color(palette().accent);
        colors.primary_hover = color(palette().accent_text);
        colors.primary_active = color(palette().accent_strong);
        colors.primary_foreground = color(palette().on_accent);
        colors.link = color(palette().accent_text);
        colors.link_hover = color(palette().accent_soft);
        colors.link_active = color(palette().accent_strong);
        colors.ring = color(palette().accent);
        colors.caret = color(palette().accent);
        colors.input = color(palette().border_strong);
        colors.selection = color_with_alpha(palette().selection);
        colors.title_bar = color(palette().background);
        colors.title_bar_border = color(palette().border);
        colors.status_bar = color(palette().background);
        colors.status_bar_border = color(palette().border);
        colors.success = color(palette().green);
        colors.warning = color(palette().amber);
        colors.danger = color(palette().close_button_hover);
        colors.danger_active = color(palette().close_button_pressed);
        colors.danger_foreground = color(CLOSE_BUTTON_ICON);
        colors.drop_target = color_with_alpha(palette().drop_background);
        colors.window_border = color(palette().border);
        colors.scrollbar_thumb = color(palette().border_strong);
        colors.scrollbar_thumb_hover = color(palette().text_faint);
        colors.list = color(palette().background);
        colors.list_hover = color(palette().row_hover);
        colors.list_active = color(palette().surface_raised);
    });
    cx.set_global(elevation_tokens());
}

fn elevation_tokens() -> ElevationTokens {
    let flyout = Elevation {
        fill: color(palette().popup),
        hover: color(palette().popup_hover),
        shadow: elevation::shadow16(),
    };
    let nested_flyout = Elevation {
        fill: color(palette().popup_nested),
        hover: color(palette().popup_nested_hover),
        shadow: elevation::shadow16(),
    };
    ElevationTokens {
        flyouts: vec![flyout.clone(), nested_flyout],
        dialog: Elevation {
            shadow: elevation::shadow64(),
            ..flyout.clone()
        },
        toast: Elevation {
            shadow: elevation::shadow8(),
            ..flyout
        },
    }
}

pub fn flyout_shadow() -> Vec<BoxShadow> {
    elevation::shadow16()
}

pub fn dialog_shadow() -> Vec<BoxShadow> {
    elevation::shadow64()
}

pub fn toast_shadow() -> Vec<BoxShadow> {
    elevation::shadow8()
}

pub fn popup_nested() -> Hsla {
    color(palette().popup_nested)
}

pub trait ElevatedSurface: Styled + Sized {
    fn flyout_surface(self) -> Self {
        self.bg(popup()).shadow(flyout_shadow())
    }

    fn nested_flyout_surface(self) -> Self {
        self.bg(popup_nested()).shadow(flyout_shadow())
    }

    fn dialog_surface(self) -> Self {
        self.bg(popup()).shadow(dialog_shadow())
    }

    fn toast_surface(self) -> Self {
        self.bg(popup()).shadow(toast_shadow())
    }
}

impl<T: Styled + Sized> ElevatedSurface for T {}

pub fn font_family() -> SharedString {
    UI_FONT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .or_else(|| system_families().and_then(|families| families.ui))
        .unwrap_or_else(|| FONT_FAMILY.into())
}

pub fn background() -> Hsla {
    color(palette().background)
}

pub fn background_hex() -> u32 {
    palette().background
}

pub fn toast_mention_fill() -> Hsla {
    color(palette().toast_mention)
}

pub fn surface() -> Hsla {
    color(palette().surface)
}

pub fn surface_raised() -> Hsla {
    color(palette().surface_raised)
}

pub fn row_hover() -> Hsla {
    color(palette().row_hover)
}

pub fn popup() -> Hsla {
    color(palette().popup)
}

pub fn popup_hover() -> Hsla {
    color(palette().popup_hover)
}

pub fn reply_surface() -> Hsla {
    color(palette().reply_surface)
}

pub fn border() -> Hsla {
    color(palette().border)
}

pub fn selection() -> Hsla {
    color_with_alpha(palette().selection)
}

pub fn border_strong() -> Hsla {
    color(palette().border_strong)
}

pub fn text() -> Hsla {
    color(palette().foreground)
}

pub fn text_strong() -> Hsla {
    color(palette().text_strong)
}

pub fn text_soft() -> Hsla {
    color(palette().text_soft)
}

pub fn text_muted() -> Hsla {
    color(palette().text_muted)
}

pub fn text_faint() -> Hsla {
    color(palette().text_faint)
}

pub fn accent() -> Hsla {
    color(palette().accent)
}

pub fn accent_text() -> Hsla {
    color(palette().accent_text)
}

pub fn accent_soft() -> Hsla {
    color(palette().accent_soft)
}

pub fn on_accent() -> Hsla {
    color(palette().on_accent)
}

pub fn bubble_own() -> Hsla {
    color(palette().bubble_own)
}

pub fn bubble_other() -> Hsla {
    color(palette().bubble_other)
}

pub fn reaction_on_own() -> Hsla {
    color(palette().reaction_on_own)
}

pub fn white() -> Hsla {
    color(WHITE)
}

pub fn mention_background(own: bool) -> Hsla {
    color(if own {
        palette().mention_background_own
    } else {
        palette().mention_background
    })
}

pub fn own_meta() -> Hsla {
    color(palette().own_meta)
}

pub fn own_read() -> Hsla {
    color(palette().own_read)
}

pub fn mention_text() -> Hsla {
    color(palette().accent_soft)
}

pub fn drop_background() -> Hsla {
    color_with_alpha(palette().drop_background)
}

pub fn code_surface() -> Hsla {
    color_with_alpha(palette().code_surface)
}

pub fn code_header_border() -> Hsla {
    color_with_alpha(palette().code_header_border)
}

pub fn inline_code_fill(own: bool) -> Hsla {
    color_with_alpha(if own {
        palette().inline_code_fill_own
    } else {
        palette().inline_code_fill
    })
}

pub fn quote_fill() -> Hsla {
    color_with_alpha(palette().quote_fill)
}

pub fn inline_code_border() -> Hsla {
    color_with_alpha(palette().inline_code_border)
}

pub fn code_frame() -> Hsla {
    color_with_alpha(palette().code_frame)
}

pub fn table_header() -> Hsla {
    color_with_alpha(palette().table_header)
}

pub fn rule(own: bool) -> Hsla {
    if own {
        color(palette().rule_own)
    } else {
        border_strong()
    }
}

pub fn badge_muted() -> Hsla {
    color(palette().badge_muted)
}

pub fn green() -> Hsla {
    color(palette().green)
}

pub fn red() -> Hsla {
    color(palette().red)
}

pub fn red_soft() -> Hsla {
    color(palette().red_soft)
}

pub fn red_tint() -> Hsla {
    color(palette().red_tint)
}

pub fn amber() -> Hsla {
    color(palette().amber)
}

pub fn out_of_office() -> Hsla {
    color(palette().out_of_office)
}

pub fn meeting_avatar() -> Hsla {
    color(palette().meeting_avatar)
}

pub fn bot_avatar() -> Hsla {
    color(palette().bot_avatar)
}

pub fn avatar_color(index: usize) -> Hsla {
    let palette = palette().avatar_palette;
    color(palette[index % palette.len()])
}

/// Colour of the calendar at `index` in the calendar list: Outlook (0) takes the
/// accent, every further calendar the next avatar palette colour.
pub fn calendar_color(index: usize) -> Hsla {
    match index {
        0 => accent(),
        index => avatar_color(index - 1),
    }
}

/// Outlook's category presets in order (`preset0` Red .. `preset24` DarkCranberry).
const CATEGORY_PRESETS: [u32; 25] = [
    0xd13438, 0xf7630c, 0x8e562e, 0xffb900, 0x107c10, 0x00b7c3, 0x498205, 0x0078d4, 0x8764b8,
    0xc50f1f, 0x69797e, 0x4a5459, 0x7a7574, 0x5d5a58, 0x393939, 0xa4262c, 0xca5010, 0x603d30,
    0xc19c00, 0x0b6a0b, 0x038387, 0x5c7e10, 0x004e8c, 0x5c2e91, 0x750b1c,
];

/// `None` for a preset Outlook does not define.
pub fn category_color(preset: u8) -> Option<Hsla> {
    CATEGORY_PRESETS
        .get(usize::from(preset))
        .map(|hex| color(*hex))
}

pub fn avatar_palette_len() -> usize {
    palette().avatar_palette.len()
}

/// The avatar colour of a person or chat, stable per id.
pub fn palette_index(key: &str) -> usize {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in key.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash as usize % avatar_palette_len()
}

#[cfg(test)]
mod tests {
    use super::{
        SCHEMES, Shade, avatar_color, avatar_palette_len, color, elevation_tokens, palette_index,
        set_thread_scheme, set_thread_shade,
    };

    #[test]
    fn calendar_colors_start_with_the_accent_then_follow_the_palette() {
        assert_eq!(super::calendar_color(0), super::accent());
        assert_eq!(super::calendar_color(1), avatar_color(0));
        assert_eq!(
            super::calendar_color(1 + avatar_palette_len()),
            avatar_color(0)
        );
    }

    #[test]
    fn category_presets_cover_outlooks_twenty_five_colors() {
        assert_eq!(super::category_color(0), Some(color(0xd13438)));
        assert_eq!(super::category_color(24), Some(color(0x750b1c)));
        assert_eq!(super::category_color(25), None);
    }

    #[test]
    fn avatar_colors_wrap_around_the_palette() {
        assert_eq!(avatar_color(0), avatar_color(avatar_palette_len()));
        assert_ne!(avatar_color(0), avatar_color(1));
    }

    #[test]
    fn flyout_over_a_dialog_takes_a_lighter_fill_than_the_dialog() {
        for scheme in SCHEMES {
            for shade in Shade::ALL {
                set_thread_scheme(Some(scheme.id));
                set_thread_shade(Some(shade));
                let palette = scheme.palette(shade);
                let tokens = elevation_tokens();
                assert_eq!(tokens.dialog.fill, color(palette.popup));
                assert_eq!(tokens.flyout_at(0).fill, color(palette.popup));
                let nested = tokens.flyout_at(1);
                assert_eq!(nested.fill, color(palette.popup_nested));
                assert_ne!(nested.hover, nested.fill);
                if shade == Shade::Dark {
                    assert!(nested.fill.l > tokens.dialog.fill.l);
                    assert!(nested.hover.l > nested.fill.l);
                    assert_ne!(nested.fill, color(palette.popup_hover));
                }
            }
        }
        set_thread_scheme(None);
        set_thread_shade(None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bundled_emoji_font_is_cbdt_noto() {
        let bytes = include_bytes!("../../../app/assets/fonts/NotoColorEmoji.ttf");
        assert!(bytes.windows(4).any(|window| window == b"CBDT"));
        assert!(bytes.windows(4).any(|window| window == b"CBLC"));
        assert!(!bytes.windows(4).any(|window| window == b"COLR"));
        let postscript: Vec<u8> = "NotoColorEmoji"
            .encode_utf16()
            .flat_map(|unit| unit.to_be_bytes())
            .collect();
        assert!(
            bytes
                .windows(postscript.len())
                .any(|window| window == postscript)
        );
    }

    #[test]
    fn fluent_shadow_blur_is_halved_for_gpui() {
        let shadow = super::flyout_shadow();
        assert_eq!(shadow[0].blur_radius, gpui_kit::px(1.));
        assert_eq!(shadow[1].offset.y, gpui_kit::px(8.));
        assert_eq!(shadow[1].blur_radius, gpui_kit::px(8.));
        assert_eq!(super::dialog_shadow()[1].blur_radius, gpui_kit::px(32.));
    }

    #[test]
    fn palette_index_is_stable_and_in_range() {
        assert_eq!(palette_index("user-1"), palette_index("user-1"));
        for key in [
            "a",
            "b",
            "demo-ada",
            "",
            "00000000-0000-0000-0000-000000000001",
        ] {
            assert!(palette_index(key) < avatar_palette_len());
        }
    }

    #[test]
    fn palette_index_spreads_over_several_colors() {
        let used: std::collections::HashSet<usize> = (0..40)
            .map(|number| palette_index(&format!("user-{number}")))
            .collect();
        assert!(used.len() >= 4);
    }
}
