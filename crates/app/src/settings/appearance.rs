use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::rows::{
    Choice, ROW_INSET, caption, control_row, radio, select_with_width, titled, toggle_row,
};
use crate::active_appearance;
use crate::active_locale;
use crate::app_state::AppState;
use crate::appearance::{AppIcon, PostInputOutline, ThemeChoice};
use crate::i18n::tr;
use crate::theme::{self, Palette};
use crate::views::title_bar::app_icon_image;
use app_base::ui_locale::LocalePreference;

const TILE_WIDTH: f32 = 168.;
const TILE_PADDING: f32 = 8.;
const TILE_GAP: f32 = 12.;
const TILE_RADIUS: f32 = 12.;
const PREVIEW_HEIGHT: f32 = 96.;
const PREVIEW_RADIUS: f32 = TILE_RADIUS - TILE_PADDING;
const PREVIEW_ICON_SIZE: f32 = 48.;
const THEME_SELECT_WIDTH: f32 = 240.;
const LANGUAGE_SELECT_WIDTH: f32 = 240.;

fn language_label(pref: LocalePreference) -> String {
    match pref {
        LocalePreference::Auto => tr("settings.appearance.language.follow_system"),
        LocalePreference::Fixed(code) => app_base::ui_locale::native_name(code),
    }
}
fn app_icon_detail() -> String {
    #[cfg(windows)]
    {
        tr("settings.appearance.app_icon_detail_windows")
    }
    #[cfg(not(windows))]
    {
        tr("settings.appearance.app_icon_detail")
    }
}

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let current = active_appearance::current(cx);
    let locale_pref = active_locale::current_preference(cx);
    let mut preferences = vec![LocalePreference::Auto];
    preferences.extend(
        app_base::ui_locale::available_locales()
            .iter()
            .copied()
            .map(LocalePreference::Fixed),
    );
    let language_choices = preferences
        .into_iter()
        .map(|pref| {
            let app = app.clone();
            Choice::new(language_label(pref), pref == locale_pref, move |cx| {
                let store = app.read(cx).store.clone();
                active_locale::set_preference(pref, &store, cx);
            })
        })
        .collect();
    let scheme_tiles = theme::SCHEMES.into_iter().map(|scheme| {
        let app = app.clone();
        tile(
            SharedString::from(format!("settings-color-scheme-{}", scheme.id)),
            scheme.name,
            scheme.id == current.color_scheme.id,
            scheme_preview(scheme.palette(theme::shade())),
        )
        .on_click(move |_, _, cx| {
            let store = app.read(cx).store.clone();
            active_appearance::set_color_scheme(scheme, &store, cx);
        })
    });
    let icon_tiles = AppIcon::ALL.into_iter().map(|icon| {
        let app = app.clone();
        tile(
            SharedString::from(format!("settings-app-icon-{}", icon.key())),
            icon.label(),
            icon == current.app_icon,
            icon_preview(icon),
        )
        .on_click(move |_, _, cx| {
            let store = app.read(cx).store.clone();
            active_appearance::set_app_icon(icon, &store, cx);
            #[cfg(target_os = "linux")]
            if !app.read(cx).mode.demo {
                active_appearance::show_app_icon_on_desktop(cx);
            }
        })
    });
    let theme_choices = ThemeChoice::ALL
        .into_iter()
        .map(|choice| {
            let app = app.clone();
            Choice::new(choice.label(), choice == current.theme, move |cx| {
                let store = app.read(cx).store.clone();
                active_appearance::set_theme(choice, &store, cx);
            })
        })
        .collect();
    let outline_choices = PostInputOutline::ALL
        .into_iter()
        .map(|choice| {
            let app = app.clone();
            Choice::new(
                choice.label(),
                choice == current.post_input_outline,
                move |cx| {
                    let store = app.read(cx).store.clone();
                    active_appearance::set_post_input_outline(choice, &store, cx);
                },
            )
        })
        .collect();
    v_flex()
        .w_full()
        .child(caption(&tr("settings.caption.language")))
        .child(control_row(
            &tr("settings.appearance.language.title"),
            &tr("settings.appearance.language.detail"),
            select_with_width(
                "settings-language",
                language_label(locale_pref),
                LANGUAGE_SELECT_WIDTH,
                false,
                language_choices,
            ),
        ))
        .child(caption(tr("settings.caption.regional_format")))
        .children(super::regional::rows(app, cx))
        .child(caption(tr("settings.caption.theme")))
        .child(control_row(
            tr("settings.appearance.theme"),
            tr("settings.appearance.theme_detail"),
            select_with_width(
                "settings-theme",
                current.theme.label(),
                THEME_SELECT_WIDTH,
                false,
                theme_choices,
            ),
        ))
        .child(control_row(
            "Input & unread highlight",
            "Color for message inputs, post/reply outlines, and unread highlights",
            select_with_width(
                "settings-post-input-outline",
                current.post_input_outline.label(),
                THEME_SELECT_WIDTH,
                false,
                outline_choices,
            ),
        ))
        .child({
            let app = app.clone();
            let auto_fold = current.auto_fold_read_posts;
            toggle_row(
                "settings-auto-fold-read-posts",
                "Auto-fold read channel posts",
                "Collapse read posts in Posts-mode channels to a single line",
                theme::text_muted(),
                auto_fold,
            )
            .on_click(move |_, _, cx| {
                let store = app.read(cx).store.clone();
                active_appearance::set_auto_fold_read_posts(!auto_fold, &store, cx);
            })
        })
        .child(control_row(
            "Custom theme file",
            theme::config_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.config/rustyteams/theme.toml".to_owned()),
            h_flex()
                .id("settings-reload-theme-file")
                .h(px(30.))
                .px(px(12.))
                .items_center()
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .hover(|btn| btn.bg(theme::popup_hover()))
                .cursor_pointer()
                .text_size(px(13.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_strong())
                .on_click(|_, _, cx| active_appearance::reload_theme_file(cx))
                .child("Reload"),
        ))
        .child(choice_group(
            tr("settings.appearance.color_scheme"),
            tr("settings.appearance.color_scheme_detail"),
            scheme_tiles,
        ))
        .child(caption(tr("settings.caption.app_icon")))
        .child(choice_group(
            tr("settings.appearance.app_icon"),
            app_icon_detail(),
            icon_tiles,
        ))
}

fn choice_group(
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    tiles: impl Iterator<Item = Stateful<Div>>,
) -> Div {
    v_flex()
        .w_full()
        .px(px(ROW_INSET))
        .py(px(12.))
        .gap(px(12.))
        .child(titled(title, detail, theme::text_muted()))
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(TILE_GAP))
                .children(tiles),
        )
}

fn tile(id: SharedString, label: &'static str, selected: bool, preview: Div) -> Stateful<Div> {
    v_flex()
        .id(id)
        .w(px(TILE_WIDTH))
        .flex_none()
        .p(px(TILE_PADDING))
        .gap(px(TILE_PADDING))
        .rounded(px(TILE_RADIUS))
        .bg(theme::surface_raised())
        .cursor_pointer()
        .hover(|tile| tile.bg(theme::popup_hover()))
        .child(preview)
        .child(
            h_flex()
                .w_full()
                .px(px(TILE_PADDING / 2.))
                .pb(px(TILE_PADDING / 2.))
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(20.))
                        .text_color(theme::text())
                        .child(label),
                )
                .child(radio(selected)),
        )
}

fn preview_frame(background: Hsla) -> Div {
    div()
        .w_full()
        .h(px(PREVIEW_HEIGHT))
        .rounded(px(PREVIEW_RADIUS))
        .overflow_hidden()
        .bg(background)
}

fn scheme_preview(palette: &Palette) -> Div {
    let fill = |hex: u32| theme::color(hex);
    let bubble = |hex: u32, width: f32| div().w(px(width)).h(px(12.)).rounded(px(6.)).bg(fill(hex));
    preview_frame(fill(palette.background)).child(
        h_flex()
            .size_full()
            .p(px(6.))
            .gap(px(6.))
            .child(
                v_flex()
                    .w(px(14.))
                    .h_full()
                    .gap(px(4.))
                    .items_center()
                    .child(
                        div()
                            .size(px(10.))
                            .rounded(px(3.))
                            .bg(fill(palette.surface_raised)),
                    )
                    .child(div().size(px(10.)).rounded(px(3.)).bg(fill(palette.accent))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .h_full()
                    .p(px(8.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(fill(palette.surface))
                    .child(h_flex().child(bubble(palette.bubble_other, 64.)))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(bubble(palette.bubble_own, 52.)),
                    )
                    .child(h_flex().child(bubble(palette.bubble_other, 40.)))
                    .child(
                        h_flex()
                            .justify_end()
                            .child(div().size(px(12.)).rounded_full().bg(fill(palette.accent))),
                    ),
            ),
    )
}

fn icon_preview(icon: AppIcon) -> Div {
    preview_frame(theme::background())
        .flex()
        .items_center()
        .justify_center()
        .child(img(app_icon_image(icon)).size(px(PREVIEW_ICON_SIZE)))
}
