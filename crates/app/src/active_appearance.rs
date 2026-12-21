use std::time::Duration;

use gpui_kit::*;
use store::Store;

use crate::appearance::{self, AppearanceSettings, FontChoice, SystemTheme, ThemeChoice};
use crate::theme::{self, AccentPreset, ColorScheme};
use crate::zoom;

#[derive(Default)]
pub struct ActiveAppearance {
    settings: AppearanceSettings,
    system: SystemTheme,
}

impl Global for ActiveAppearance {}

/// Changes when text measures differently, so views that keep row heights measure again.
#[derive(Default)]
pub struct TextMetricsRevision(u32);

impl Global for TextMetricsRevision {}

pub fn system_theme(appearance: WindowAppearance) -> SystemTheme {
    SystemTheme {
        dark: matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
        high_contrast: appearance::system_high_contrast(),
    }
}

/// How long to wait after a theme file changed before it is read.
const THEME_FILE_SETTLE: Duration = Duration::from_millis(150);

pub fn install(store: &Store, cx: &mut App) {
    // Before the settings load: the saved scheme may be a custom one.
    theme::custom::apply_sources(theme::custom::read_sources());
    let settings = appearance::load(store);
    let system = system_theme(cx.window_appearance());
    theme::activate_scheme(settings.color_scheme);
    theme::set_active_accent(settings.accent);
    theme::set_active_shade(settings.theme.shade(system));
    theme::set_chosen_fonts(settings.ui_font.clone(), settings.code_font.clone());
    apply_font_choice(settings.font, cx);
    zoom::set_factor(settings.zoom);
    cx.set_global(ActiveAppearance { settings, system });
}

/// Point the theme at the desktop fonts or back at the bundled one. The caller runs
/// `theme::apply` afterwards when the UI is already up.
fn apply_font_choice(choice: FontChoice, cx: &App) {
    let fonts = match choice {
        FontChoice::Teams => None,
        FontChoice::System => Some(app_base::system_font::detect()),
    };
    theme::use_system_fonts(fonts, cx);
}

pub fn current(cx: &App) -> AppearanceSettings {
    cx.try_global::<ActiveAppearance>()
        .map(|active| active.settings.clone())
        .unwrap_or_default()
}

/// The shade the user picked, before a scheme locked to one shade has its say.
pub fn chosen_shade(cx: &App) -> crate::theme::Shade {
    current(cx).theme.shade(system(cx))
}

fn system(cx: &App) -> SystemTheme {
    cx.try_global::<ActiveAppearance>()
        .map(|active| active.system)
        .unwrap_or_default()
}

fn store_settings(settings: AppearanceSettings, store: &Store, cx: &mut App) {
    appearance::save(store, &settings);
    store_settings_in_memory(settings, cx);
}

fn store_settings_in_memory(settings: AppearanceSettings, cx: &mut App) {
    let system = system(cx);
    cx.set_global(ActiveAppearance { settings, system });
}

fn restyle(cx: &mut App) {
    let active = cx.global::<ActiveAppearance>();
    let shade = active.settings.theme.shade(active.system);
    theme::activate_scheme(active.settings.color_scheme);
    theme::set_active_accent(active.settings.accent);
    theme::set_active_shade(shade);
    theme::apply(cx);
    cx.refresh_windows();
}

/// Takes the custom themes just read. When they differ from the installed ones, the chosen
/// scheme is looked up again, so a changed theme restyles the app at once. A scheme whose file
/// is gone for a moment (an editor may replace a file) stays as it was, and the saved choice is
/// untouched.
fn apply_theme_files(sources: Vec<theme::custom::ThemeSource>, cx: &mut App) {
    if !theme::custom::apply_sources(sources) || cx.try_global::<ActiveAppearance>().is_none() {
        return;
    }
    let settings = current(cx);
    let pending = settings.pending_scheme.and_then(theme::scheme_by_id);
    let settings = AppearanceSettings {
        color_scheme: pending
            .or_else(|| theme::scheme_by_id(settings.color_scheme.id))
            .unwrap_or(settings.color_scheme),
        pending_scheme: settings.pending_scheme.filter(|_| pending.is_none()),
        ..settings
    };
    store_settings_in_memory(settings, cx);
    restyle(cx);
}

/// Follows the theme files for as long as the app runs, so saving one restyles Rusty Teams
/// without a restart.
pub fn watch_theme_files(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut watcher = theme::watch::ThemeWatcher::new();
        loop {
            watcher.retarget(theme::custom::watch_targets());
            let sources = cx
                .background_spawn(async { theme::custom::read_sources() })
                .await;
            cx.update(|cx| apply_theme_files(sources, cx));
            if !watcher.changed().await {
                break;
            }
            // A save is several file events; read once the burst has passed.
            cx.background_executor().timer(THEME_FILE_SETTLE).await;
            watcher.settle();
        }
    })
    .detach();
}

pub fn set_color_scheme(scheme: &'static ColorScheme, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        color_scheme: scheme,
        pending_scheme: None,
        ..current(cx)
    };
    store_settings(settings, store, cx);
    restyle(cx);
}

fn apply_fonts(settings: AppearanceSettings, store: &Store, cx: &mut App) {
    theme::set_chosen_fonts(settings.ui_font.clone(), settings.code_font.clone());
    store_settings(settings, store, cx);
    theme::apply(cx);
    let revision = cx
        .try_global::<TextMetricsRevision>()
        .map_or(0, |revision| revision.0);
    cx.set_global(TextMetricsRevision(revision.wrapping_add(1)));
    cx.refresh_windows();
}

/// Chooses the interface font. `None` returns to the default.
pub fn set_ui_font(font: Option<SharedString>, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        ui_font: font,
        ..current(cx)
    };
    apply_fonts(settings, store, cx);
}

/// Chooses the font for code. `None` returns to the automatic choice.
pub fn set_code_font(font: Option<SharedString>, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        code_font: font,
        ..current(cx)
    };
    apply_fonts(settings, store, cx);
}

pub fn set_accent(accent: AccentPreset, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        accent,
        ..current(cx)
    };
    store_settings(settings, store, cx);
    restyle(cx);
}

pub fn set_font(choice: FontChoice, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        font: choice,
        ..current(cx)
    };
    store_settings(settings, store, cx);
    apply_font_choice(choice, cx);
    theme::apply(cx);
    cx.refresh_windows();
}

pub fn set_theme(choice: ThemeChoice, store: &Store, cx: &mut App) {
    let settings = AppearanceSettings {
        theme: choice,
        ..current(cx)
    };
    store_settings(settings, store, cx);
    restyle(cx);
}

pub fn system_appearance_changed(appearance: WindowAppearance, cx: &mut App) {
    let system = system_theme(appearance);
    if cx.try_global::<ActiveAppearance>().is_none() || self::system(cx) == system {
        return;
    }
    let settings = current(cx);
    cx.set_global(ActiveAppearance { settings, system });
    restyle(cx);
}

/// The dock and app grid show the `.desktop` icon; it follows the chosen app icon.
#[cfg(target_os = "linux")]
pub fn show_app_icon_on_desktop(cx: &App) {
    let icon = current(cx).app_icon;
    app_base::linux_desktop::show_app_icon(icon.png(), icon == appearance::AppIcon::default());
}

pub fn set_zoom(zoom: f32, store: &Store, cx: &mut App) -> bool {
    let current = current(cx);
    if (current.zoom - zoom).abs() < f32::EPSILON {
        return false;
    }
    let settings = AppearanceSettings { zoom, ..current };
    store_settings(settings, store, cx);
    zoom::set_factor(zoom);
    cx.refresh_windows();
    true
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard};

    use gpui_kit::{TestAppContext, WindowAppearance};
    use store::Store;

    use super::{
        apply_theme_files, current, install, set_color_scheme, set_font, set_theme, set_zoom,
        system_appearance_changed,
    };
    use crate::appearance::{self, AppearanceSettings, FontChoice, ThemeChoice};
    use crate::theme::{self, Shade};

    /// The active scheme and shade are process-wide (`theme::set_active_scheme` and
    /// friends), and every test here writes and reads them end to end. The harness
    /// runs tests in parallel threads, so without this lock a sibling `install()`
    /// resets the scheme to the default between one test's write and its assertion.
    static THEME_STATE: Mutex<()> = Mutex::new(());

    fn theme_state() -> MutexGuard<'static, ()> {
        THEME_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[gpui_kit::test]
    fn switching_saves_and_applies_live(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            theme::set_thread_scheme(None);
            theme::set_thread_shade(None);
            assert_eq!(current(cx), AppearanceSettings::default());
            let teams = theme::scheme_by_id("teams").expect("teams scheme");
            set_color_scheme(teams, &store, cx);
            assert_eq!(theme::scheme().id, "teams");
            assert_eq!(theme::accent(), theme::color(teams.dark.accent));
            assert_eq!(appearance::load(&store), current(cx));
            set_theme(ThemeChoice::Light, &store, cx);
            assert_eq!(theme::shade(), Shade::Light);
            assert_eq!(theme::background(), theme::color(teams.light.background));
            assert_eq!(appearance::load(&store).theme, ThemeChoice::Light);
            set_color_scheme(theme::default_scheme(), &store, cx);
            set_theme(ThemeChoice::Dark, &store, cx);
            assert_eq!(theme::scheme().id, "rusty-teams");
            assert_eq!(theme::shade(), Shade::Dark);
        });
    }

    #[gpui_kit::test]
    fn font_choice_is_saved_and_teams_restores_the_bundled_font(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            assert_eq!(current(cx).font, FontChoice::default());
            set_font(FontChoice::System, &store, cx);
            assert_eq!(appearance::load(&store).font, FontChoice::System);
            set_font(FontChoice::Teams, &store, cx);
            assert_eq!(appearance::load(&store).font, FontChoice::Teams);
            assert_eq!(theme::font_family().as_ref(), "Google Sans Flex");
        });
    }

    #[gpui_kit::test]
    fn a_changed_theme_file_restyles_the_running_app(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        let file = |text: &str| {
            vec![theme::custom::ThemeSource {
                id: "custom-restyle-test".to_owned(),
                name: "Restyle test".to_owned(),
                theme: theme::custom::ThemeSpec::parse(text).expect("test theme"),
            }]
        };
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            apply_theme_files(
                file("background = \"#112233\"\nforeground = \"#e0e0e0\""),
                cx,
            );
            let scheme = theme::scheme_by_id("custom-restyle-test").expect("custom scheme");
            set_color_scheme(scheme, &store, cx);
            assert_eq!(theme::scheme().id, "custom-restyle-test");
            assert_eq!(theme::shade(), Shade::Dark);
            let dark_background = theme::background();

            apply_theme_files(
                file("background = \"#f5f0e0\"\nforeground = \"#202020\""),
                cx,
            );
            assert_eq!(theme::scheme().id, "custom-restyle-test");
            assert_eq!(theme::shade(), Shade::Light);
            assert_ne!(theme::background(), dark_background);
            assert_eq!(current(cx).color_scheme.id, "custom-restyle-test");

            // A file that is gone for a moment leaves the app as it looks.
            let light_background = theme::background();
            apply_theme_files(Vec::new(), cx);
            assert_eq!(theme::scheme().id, "custom-restyle-test");
            assert_eq!(theme::background(), light_background);

            set_color_scheme(theme::default_scheme(), &store, cx);
        });
    }

    #[gpui_kit::test]
    fn a_saved_scheme_whose_file_shows_up_later_is_picked_up(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        store
            .set_meta("appearance.settings", "color_scheme=custom-late-test")
            .ok();
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            assert_eq!(current(cx).pending_scheme, Some("custom-late-test"));
            set_zoom(1.25, &store, cx);
            assert!(
                store
                    .meta("appearance.settings")
                    .unwrap()
                    .unwrap()
                    .contains("color_scheme=custom-late-test")
            );
            apply_theme_files(
                vec![theme::custom::ThemeSource {
                    id: "custom-late-test".to_owned(),
                    name: "Late".to_owned(),
                    theme: theme::custom::ThemeSpec::parse(
                        "background = \"#112233\"\nforeground = \"#e0e0e0\"",
                    )
                    .unwrap(),
                }],
                cx,
            );
            assert_eq!(theme::scheme().id, "custom-late-test");
            assert_eq!(current(cx).pending_scheme, None);
            set_color_scheme(theme::default_scheme(), &store, cx);
            apply_theme_files(Vec::new(), cx);
        });
    }

    #[gpui_kit::test]
    fn follow_os_tracks_the_window_appearance_at_runtime(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            set_theme(ThemeChoice::FollowOperatingSystem, &store, cx);
            system_appearance_changed(WindowAppearance::Dark, cx);
            assert_eq!(theme::shade(), Shade::Dark);
            system_appearance_changed(WindowAppearance::Light, cx);
            assert_eq!(theme::shade(), Shade::Light);
            set_theme(ThemeChoice::Dark, &store, cx);
            system_appearance_changed(WindowAppearance::Light, cx);
            assert_eq!(theme::shade(), Shade::Dark);
        });
    }

    #[gpui_kit::test]
    fn zoom_is_saved_and_unchanged_steps_report_nothing(cx: &mut TestAppContext) {
        let _theme_state = theme_state();
        let store = Store::open_in_memory().expect("in-memory store");
        cx.update(|cx| {
            gpui_kit::init(cx);
            install(&store, cx);
            assert!(set_zoom(1.25, &store, cx));
            assert!(!set_zoom(1.25, &store, cx));
            assert_eq!(appearance::load(&store).zoom, 1.25);
            assert!(set_zoom(1., &store, cx));
        });
    }
}
