use std::time::Duration;

use app_base::user_activity;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::Button,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{ChatSettingChange, TranslationBehavior};

use super::account::{UP_ARROW, account_select};
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::notify::NotificationCenter;
use crate::notify::rules::Settings;
use crate::theme;
use crate::views::app_hooks::UserInputHandle;
use crate::views::settings_rows::{Choice, caption, control_row, select, text_button, toggle_row};
use crate::views::widgets::icon;

const CHIP_HEIGHT: f32 = 24.;
const DISABLED_OPACITY: f32 = 0.4;
const LANGUAGE_MENU_HEIGHT: f32 = 320.;

fn startup_rows(center: &Entity<NotificationCenter>, cx: &App) -> [Stateful<Div>; 2] {
    let startup = center.read(cx).startup();
    let (auto_start_center, background_center) = (center.clone(), center.clone());
    [
        toggle_row(
            "settings-auto-start",
            tr("settings.general.auto_start"),
            "",
            theme::text_muted(),
            startup.auto_start,
        )
        .on_click(move |_, _, cx| {
            auto_start_center.update(cx, |center, cx| {
                center.set_auto_start(!startup.auto_start, cx)
            })
        }),
        toggle_row(
            "settings-open-in-background",
            tr("settings.general.open_in_background"),
            "",
            theme::text_muted(),
            startup.open_in_background,
        )
        .when(!startup.auto_start, |row| row.opacity(DISABLED_OPACITY))
        .when(startup.auto_start, |row| {
            row.on_click(move |_, _, cx| {
                background_center.update(cx, |center, cx| {
                    center.set_open_in_background(!startup.open_in_background, cx)
                })
            })
        }),
    ]
}

pub fn render(center: &Entity<NotificationCenter>, app: &Entity<AppState>, cx: &App) -> Div {
    let settings = center.read(cx).settings();
    v_flex()
        .w_full()
        .child(caption(tr("settings.caption.system")))
        .children(startup_rows(center, cx))
        .child(reopen_row(app, cx))
        .child(settings_toggle(
            center,
            (
                "settings-show-in-tray",
                tr("settings.general.show_in_tray"),
                tr("settings.general.show_in_tray_detail"),
            ),
            settings.show_in_tray,
            |settings| settings.show_in_tray = !settings.show_in_tray,
        ))
        .when(settings.show_in_tray, |rows| {
            rows.child(settings_toggle(
                center,
                (
                    "settings-close-to-tray",
                    tr("settings.general.close_to_tray"),
                    tr("settings.general.close_to_tray_detail"),
                ),
                settings.close_to_tray,
                |settings| settings.close_to_tray = !settings.close_to_tray,
            ))
        })
        .child(confirm_quit_row(app, cx))
        .child(ask_where_row(app, cx))
        .when(app.read(cx).mode.capabilities().work_presence, |rows| {
            rows.child(away_after_row(app, cx))
        })
        .children(external_browser_rows(app, cx))
        .children(install_rows(cx))
        .children(update_rows(cx))
        .child(caption(tr("settings.caption.compose_box")))
        .child(account_select(
            app,
            (
                "settings-up-arrow",
                tr("settings.general.up_arrow"),
                tr("settings.general.up_arrow_detail"),
            ),
            &UP_ARROW,
            app.read(cx).account_chat_settings().up_arrow,
            ChatSettingChange::UpArrow,
        ))
        .child(caption(tr("settings.caption.spellcheck")))
        .children(spellcheck_rows(app, cx))
        .child(caption(tr("settings.caption.translation")))
        .children(translation_rows(app, cx))
        .when(app.read(cx).mode.capabilities().work_presence, |rows| {
            let out_of_office_app = app.clone();
            let detail = crate::out_of_office::summary_label(app.read(cx).out_of_office.as_ref());
            rows.child(caption(tr("settings.caption.out_of_office")))
                .child(control_row(
                    tr("settings.general.out_of_office"),
                    detail,
                    text_button("settings-out-of-office", tr("settings.general.schedule"))
                        .debug_selector(|| "settings-out-of-office".into())
                        .on_click(move |_, window, cx| {
                            crate::views::out_of_office_dialog::open_out_of_office_dialog(
                                out_of_office_app.clone(),
                                window,
                                cx,
                            );
                        }),
                ))
        })
}

fn spellcheck_rows(app: &Entity<AppState>, cx: &App) -> Vec<AnyElement> {
    let spellcheck = &app.read(cx).spellcheck;
    let enabled = spellcheck.enabled;
    let toggle_app = app.clone();
    let toggle = toggle_row(
        "settings-spellcheck",
        tr("settings.general.spellcheck"),
        tr("settings.general.spellcheck_detail"),
        theme::text_muted(),
        enabled,
    )
    .on_click(move |_, _, cx| {
        toggle_app.update(cx, |state, cx| state.set_spellcheck_enabled(!enabled, cx))
    })
    .into_any_element();
    if !enabled {
        return vec![toggle];
    }
    let failed: Vec<String> = spellcheck
        .failed
        .iter()
        .map(|code| crate::spellcheck::native_name(code).to_owned())
        .collect();
    let detail = if failed.is_empty() {
        tr("settings.general.spellcheck_languages_detail")
    } else {
        tr_with(
            "settings.general.spellcheck_download_failed",
            &[("languages", &failed.join(", "))],
        )
    };
    vec![
        toggle,
        control_row(
            tr("settings.general.spellcheck_languages"),
            detail,
            spellcheck_chips(app, cx),
        )
        .into_any_element(),
    ]
}

fn language_chip(label: String, remove: Option<(String, Entity<AppState>)>) -> Div {
    h_flex()
        .h(px(CHIP_HEIGHT))
        .pl(px(8.))
        .when(remove.is_none(), |chip| chip.pr(px(8.)))
        .gap(px(4.))
        .items_center()
        .rounded(px(6.))
        .bg(theme::surface_raised())
        .text_size(px(12.))
        .text_color(theme::text_strong())
        .child(label)
        .children(remove.map(|(code, app)| {
            div()
                .id(SharedString::from(format!(
                    "settings-spellcheck-remove-{code}"
                )))
                .w(px(16.))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(icon(IconName::X, 10., theme::text_faint()))
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| state.remove_spellcheck_language(&code, cx))
                })
        }))
}

fn spellcheck_chips(app: &Entity<AppState>, cx: &App) -> Div {
    let spellcheck = &app.read(cx).spellcheck;
    let chips = spellcheck
        .languages
        .iter()
        .filter(|code| !spellcheck.downloading.contains(*code))
        .map(|code| {
            language_chip(
                crate::spellcheck::native_name(code).to_owned(),
                Some((code.clone(), app.clone())),
            )
        });
    let mut downloading: Vec<&String> = spellcheck.downloading.iter().collect();
    downloading.sort();
    let pending = downloading.into_iter().map(|code| {
        language_chip(
            tr_with(
                "settings.general.spellcheck_downloading",
                &[("language", crate::spellcheck::native_name(code))],
            ),
            None,
        )
    });
    let addable = crate::spellcheck::LANGUAGES
        .iter()
        .filter(|language| {
            !spellcheck
                .languages
                .iter()
                .chain(spellcheck.downloading.iter())
                .any(|code| code == language.code)
        })
        .map(|language| {
            let (app, code) = (app.clone(), language.code);
            Choice::new(language.name.to_owned(), false, move |cx| {
                app.update(cx, |state, cx| state.add_spellcheck_language(code, cx))
            })
        })
        .collect();
    h_flex()
        .flex_wrap()
        .justify_end()
        .gap(px(6.))
        .items_center()
        .children(chips)
        .children(pending)
        .child(add_language_button("settings-spellcheck-add", addable))
}

fn settings_toggle(
    center: &Entity<NotificationCenter>,
    (id, title, detail): (&'static str, String, String),
    enabled: bool,
    change: fn(&mut Settings),
) -> Stateful<Div> {
    let center = center.clone();
    toggle_row(id, title, detail, theme::text_muted(), enabled).on_click(move |_, _, cx| {
        center.update(cx, |center, cx| center.update_settings(cx, change))
    })
}

/// The same setting as "Always ask before quitting" in the quit question. Kept in the
/// local database: Teams has no such setting.
fn confirm_quit_row(app: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let store = app.read(cx).store.clone();
    let enabled = crate::quit_confirm::load_confirm(&store);
    let detail = if cfg!(target_os = "macos") {
        tr("settings.general.confirm_quit_in_call_detail_macos")
    } else {
        tr("settings.general.confirm_quit_in_call_detail")
    };
    toggle_row(
        "settings-confirm-quit-in-call",
        tr("settings.general.confirm_quit_in_call"),
        detail,
        theme::text_muted(),
        enabled,
    )
    .on_click(move |_, window, _| {
        crate::quit_confirm::save_confirm(&store, !enabled);
        window.refresh();
    })
}

/// Local database, per account and org, like the view it brings back.
fn reopen_row(app: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let store = app.read(cx).store.clone();
    let enabled = crate::reopen_view::load_reopen(&store);
    toggle_row(
        "settings-reopen-last-view",
        tr("settings.general.reopen_last_view"),
        tr("settings.general.reopen_last_view_detail"),
        theme::text_muted(),
        enabled,
    )
    .on_click(move |_, window, _| {
        crate::reopen_view::save_reopen(&store, !enabled);
        window.refresh();
    })
}

/// Local database, like the quit question. Teams has it under Files and links.
fn ask_where_row(app: &Entity<AppState>, cx: &App) -> Stateful<Div> {
    let store = app.read(cx).store.clone();
    let enabled = app_base::downloads::load_ask_where(&store);
    toggle_row(
        "settings-ask-where-to-save",
        tr("settings.general.ask_where_to_save"),
        tr("settings.general.ask_where_to_save_detail"),
        theme::text_muted(),
        enabled,
    )
    .on_click(move |_, window, _| {
        app_base::downloads::save_ask_where(&store, !enabled);
        window.refresh();
    })
}

/// Local database, one value per account for every org (ADR 0066). Teams has no such setting;
/// it always uses five minutes, the default here (#774). Applied at the next sample.
fn away_after_row(app: &Entity<AppState>, cx: &App) -> Div {
    let store = app.read(cx).store.clone();
    let current = user_activity::load_away_after(&store);
    let choice = |away_after: Option<Duration>| {
        let store = store.clone();
        Choice::new(
            away_after_label(away_after),
            away_after == current,
            move |cx| {
                user_activity::save_away_after(&store, away_after);
                if let Some(input) = cx.try_global::<UserInputHandle>() {
                    input.0.set_away_after(away_after);
                }
                cx.refresh_windows();
            },
        )
    };
    let choices = user_activity::AWAY_AFTER_MINUTES
        .iter()
        .map(|minutes| choice(Some(Duration::from_secs(minutes * 60))))
        .chain([choice(None)])
        .collect();
    control_row(
        tr("settings.general.away_after"),
        tr("settings.general.away_after_detail"),
        select(
            "settings-away-after",
            away_after_label(current),
            false,
            choices,
        ),
    )
}

fn away_after_label(away_after: Option<Duration>) -> String {
    match away_after.map(|after| after.as_secs() / 60) {
        Some(60) => tr("status.duration_1_hour"),
        Some(120) => tr("status.duration_2_hours"),
        Some(minutes) => tr_with(
            "settings.calendar.minutes",
            &[("count", &minutes.to_string())],
        ),
        None => tr("settings.general.away_after_never"),
    }
}

/// Linux only: the application menu install and the install question. A packaged app only gets
/// the Remove of a copy installed before.
fn install_rows(cx: &App) -> Vec<AnyElement> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        Vec::new()
    }
    #[cfg(target_os = "linux")]
    {
        use std::collections::HashMap;

        use crate::i18n::tr_args;
        use crate::linux_install::{self, Installation};
        use crate::views::settings_rows::{control_row, text_button};

        let with = |key: &str, name: &str, value: String| {
            let mut args = HashMap::new();
            args.insert(name.to_owned(), value);
            tr_args(key, &args)
        };
        let folder = linux_install::install_folder();
        let installation = linux_install::installation();
        // A deb, rpm, Flatpak, Nix or AppImage brings its own menu entry: installing would add a
        // second copy with an entry of its own. A copy installed before can still be removed.
        let packaged = linux_install::is_packaged();
        if packaged && installation == Installation::NotInstalled {
            return Vec::new();
        }
        let detail = match installation {
            Installation::Running => with("install.installed_detail", "folder", folder),
            Installation::OtherCopy => with("install.other_copy_detail", "folder", folder),
            Installation::NotInstalled => tr("install.not_installed_detail"),
        };
        let mut buttons = h_flex().gap(px(8.)).flex_none();
        if installation != Installation::Running && !packaged {
            let label = match installation {
                Installation::OtherCopy => tr("install.replace"),
                _ => tr("install.move"),
            };
            buttons = buttons.child(
                text_button("settings-install", label)
                    .on_click(|_, _, cx| linux_install::install_now(cx)),
            );
        }
        if installation != Installation::NotInstalled {
            buttons = buttons.child(
                text_button("settings-install-remove", tr("install.remove"))
                    .on_click(|_, _, cx| linux_install::remove(cx)),
            );
        }
        let mut rows =
            vec![control_row(tr("install.menu_title"), detail, buttons).into_any_element()];
        if installation != Installation::Running && !packaged {
            let asks = linux_install::asks_on_start(cx);
            rows.push(
                toggle_row(
                    "settings-install-ask",
                    tr("install.ask_on_start"),
                    "",
                    theme::text_muted(),
                    asks,
                )
                .on_click(move |_, _, cx| linux_install::set_asks_on_start(!asks, cx))
                .into_any_element(),
            );
        }
        rows
    }
}

/// Same release check on every OS. Flatpak hides it; the package owns updates.
fn update_rows(cx: &App) -> Vec<AnyElement> {
    if !crate::linux_update::checks_releases() {
        return Vec::new();
    }
    use std::collections::HashMap;

    use crate::i18n::tr_args;
    use crate::views::settings_rows::{control_row, text_button};

    let version = app_base::version::running_release().to_owned();
    let mut version_args = HashMap::new();
    version_args.insert("version".to_owned(), version);
    let detail_key = if app_base::version::release_tag().is_some() {
        "install.updates_detail"
    } else {
        "install.updates_detail_dev"
    };
    let automatic = crate::linux_update::enabled(cx);
    vec![
        toggle_row(
            "settings-auto-updates",
            tr("install.auto_updates"),
            tr("install.auto_updates_detail"),
            theme::text_muted(),
            automatic,
        )
        .on_click(move |_, _, cx| crate::linux_update::set_enabled(!automatic, cx))
        .into_any_element(),
        control_row(
            tr("install.updates_title"),
            tr_args(detail_key, &version_args),
            text_button("settings-check-updates", tr("install.check_now"))
                .on_click(|_, _, cx| crate::linux_update::check(true, cx)),
        )
        .into_any_element(),
    ]
}

fn external_browser_rows(app: &Entity<AppState>, cx: &App) -> Vec<AnyElement> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (app, cx);
        return Vec::new();
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use crate::external_browser::{self, ExternalBrowser};

        let selected = external_browser::load(&app.read(cx).store);
        let current_label = external_browser::available_choices()
            .iter()
            .find(|choice| choice.id == selected.id())
            .map(|choice| {
                if external_browser::is_system_id(&choice.id) {
                    tr("settings.general.external_browser_system")
                } else {
                    choice.label.clone()
                }
            })
            .unwrap_or_else(|| tr("settings.general.external_browser_system"));
        let choices: Vec<Choice> = external_browser::available_choices()
            .iter()
            .map(|choice| {
                let label = if external_browser::is_system_id(&choice.id) {
                    tr("settings.general.external_browser_system")
                } else {
                    choice.label.clone()
                };
                let is_selected = selected.id() == choice.id;
                let (app, id) = (app.clone(), choice.id.clone());
                Choice::new(label, is_selected, move |cx| {
                    app.update(cx, |state, cx| {
                        let browser = if external_browser::is_system_id(&id) {
                            ExternalBrowser::System
                        } else {
                            ExternalBrowser::Program(id.clone())
                        };
                        external_browser::save(&state.store, &browser);
                        cx.notify();
                    });
                })
            })
            .collect();
        vec![
            caption(tr("settings.caption.browser")).into_any_element(),
            sign_in_browser_row(),
            control_row(
                tr("settings.general.external_browser"),
                tr("settings.general.external_browser_detail"),
                select("settings-external-browser", current_label, false, choices),
            )
            .into_any_element(),
        ]
    }
}

/// The browser the Teams session runs in. Changing it restarts the app, which stops the old
/// browser on the way out and starts the new one.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sign_in_browser_row() -> AnyElement {
    use std::sync::LazyLock;

    use browser::{InstalledBrowser, SignInBrowser};

    static INSTALLED: LazyLock<Vec<InstalledBrowser>> = LazyLock::new(browser::installed_browsers);
    static AUTOMATIC: LazyLock<Option<String>> = LazyLock::new(|| {
        browser::automatic_browser(&INSTALLED).map(|browser| browser.name.clone())
    });
    // Read once: choosing another browser restarts the app.
    static LISTENS_ON_PORT: LazyLock<bool> =
        LazyLock::new(|| browser::Config::detect().is_ok_and(|config| config.listens_on_port()));

    let saved = SignInBrowser::load();
    let automatic_label = match AUTOMATIC.as_deref() {
        Some(name) => format!(
            "{} ({name})",
            tr("settings.general.sign_in_browser_automatic")
        ),
        None => tr("settings.general.sign_in_browser_automatic"),
    };
    let options = std::iter::once((SignInBrowser::Automatic, automatic_label)).chain(
        INSTALLED.iter().map(|browser| {
            (
                SignInBrowser::Program(browser.path.clone()),
                browser.name.clone(),
            )
        }),
    );
    let mut current_label = None;
    let choices: Vec<Choice> = options
        .map(|(option, label)| {
            let is_selected = option == saved;
            if is_selected {
                current_label = Some(label.clone());
            }
            Choice::new(label, is_selected, move |cx| {
                if is_selected {
                    return;
                }
                match option.save() {
                    Ok(()) => restart_app(cx),
                    Err(error) => {
                        app_base::diagnostics::record(format!("sign-in browser not saved: {error}"))
                    }
                }
            })
        })
        .collect();
    let current_label =
        current_label.unwrap_or_else(|| tr("settings.general.sign_in_browser_automatic"));
    let mut detail = tr("settings.general.sign_in_browser_detail");
    if *LISTENS_ON_PORT {
        detail = format!(
            "{detail} {}",
            tr("settings.general.sign_in_browser_port_note")
        );
    }
    control_row(
        tr("settings.general.sign_in_browser"),
        detail,
        select("settings-sign-in-browser", current_label, false, choices),
    )
    .into_any_element()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn restart_app(cx: &mut App) {
    let open_link = cx
        .try_global::<crate::app_state::AppHandle>()
        .and_then(|handle| handle.0.read(cx).pending_link_to_keep().map(str::to_owned));
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .args(app_base::start_flags::restart_arguments_with_link(
                open_link.as_deref(),
            ))
            .env(
                app_base::updater::RELAUNCH_ENV,
                std::process::id().to_string(),
            )
            .spawn()
    });
    match spawned {
        Ok(_) => cx.quit(),
        Err(error) => app_base::diagnostics::record(format!(
            "restart for the sign-in browser failed: {error}"
        )),
    }
}

fn translation_rows(app: &Entity<AppState>, cx: &App) -> Vec<AnyElement> {
    let state = app.read(cx);
    if state.translation.settings.is_none() {
        return vec![
            control_row(
                tr("settings.general.translation_title"),
                tr("settings.general.translation_not_loaded"),
                div(),
            )
            .into_any_element(),
        ];
    }
    let translation = &state.translation;
    let target = translation.target();
    let behavior = translation.behavior();
    let targets = translation
        .languages
        .iter()
        .map(|language| {
            let (app, code) = (app.clone(), language.code.clone());
            Choice::new(language.name.clone(), language.code == target, move |cx| {
                app.update(cx, |state, cx| state.set_translation_target(&code, cx))
            })
        })
        .collect();
    let behavior_options = [
        (
            tr("settings.general.behavior_ask"),
            TranslationBehavior::Ask,
        ),
        (
            tr("settings.general.behavior_auto"),
            TranslationBehavior::Auto,
        ),
        (
            tr("settings.general.behavior_never"),
            TranslationBehavior::Never,
        ),
    ];
    let behavior_label = behavior_options
        .iter()
        .find(|(_, choice)| *choice == behavior)
        .map_or(String::new(), |(label, _)| label.clone());
    let behaviors = behavior_options
        .into_iter()
        .map(|(label, choice)| {
            let app = app.clone();
            Choice::new(label, behavior == choice, move |cx| {
                app.update(cx, |state, cx| state.set_translation_behavior(choice, cx))
            })
        })
        .collect();
    vec![
        control_row(
            tr("settings.general.translate_into"),
            tr("settings.chats.read_from_account"),
            select(
                "settings-translation-target",
                translation.language_name(&target),
                false,
                targets,
            ),
        )
        .into_any_element(),
        control_row(
            tr("settings.general.behavior_title"),
            "",
            select(
                "settings-translation-behavior",
                behavior_label,
                false,
                behaviors,
            ),
        )
        .into_any_element(),
        control_row(
            tr("settings.general.never_translate"),
            "",
            never_chips(app, &target, cx),
        )
        .into_any_element(),
    ]
}

fn never_chips(app: &Entity<AppState>, target: &str, cx: &App) -> Div {
    let translation = &app.read(cx).translation;
    let never: Vec<String> = translation
        .display_codes()
        .into_iter()
        .filter(|code| code != target)
        .collect();
    let chips = never.iter().map(|code| {
        let (remove_app, remove_code) = (app.clone(), code.clone());
        h_flex()
            .h(px(CHIP_HEIGHT))
            .pl(px(8.))
            .gap(px(4.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::surface_raised())
            .text_size(px(12.))
            .text_color(theme::text_strong())
            .child(translation.language_name(code))
            .child(
                div()
                    .id(SharedString::from(format!("settings-never-remove-{code}")))
                    .w(px(16.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(icon(IconName::X, 10., theme::text_faint()))
                    .on_click(move |_, _, cx| {
                        remove_app.update(cx, |state, cx| {
                            state.allow_translating_language(&remove_code, cx)
                        })
                    }),
            )
    });
    let addable = translation
        .languages
        .iter()
        .filter(|language| language.code != target && !never.contains(&language.code))
        .map(|language| {
            let (app, code) = (app.clone(), language.code.clone());
            Choice::new(language.name.clone(), false, move |cx| {
                app.update(cx, |state, cx| state.never_translate_language(&code, cx))
            })
        })
        .collect();
    h_flex()
        .flex_wrap()
        .justify_end()
        .gap(px(6.))
        .items_center()
        .children(chips)
        .child(add_language_button("settings-never-add", addable))
}

fn add_language_button(id: &'static str, choices: Vec<Choice>) -> impl IntoElement {
    Button::new(id)
        .outline()
        .h(px(CHIP_HEIGHT))
        .px(px(8.))
        .rounded(px(6.))
        .text_size(px(12.))
        .text_color(theme::accent_text())
        .label(format!("+ {}", tr("common.add")))
        .dropdown_menu(move |menu, _, _| {
            choices.iter().fold(
                menu.max_h(px(LANGUAGE_MENU_HEIGHT)).scrollable(true),
                |menu, choice| {
                    let choose = choice.choose.clone();
                    menu.item(
                        PopupMenuItem::new(choice.label.clone())
                            .on_click(move |_, _, cx| choose(cx)),
                    )
                },
            )
        })
}
