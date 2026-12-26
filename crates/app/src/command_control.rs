//! What `teams app quit`, `teams app update` and `teams setting` do in the program itself.

use std::time::Duration;

use app_agents_state::agent_api::AppControl;
use app_base::ui_locale::LocalePreference;
use app_ui_kit::appearance::ThemeChoice;
use gpui_kit::{App, Global, WeakEntity};
use store::Store;

use crate::quit::{self, QuitFrom};
use crate::updater::UpdateStatus;
use crate::views::shell::AppShell;
use crate::{active_appearance, active_locale};

/// The command gets its answer before the app is gone.
const ANSWER_TIME: Duration = Duration::from_millis(500);

/// The main window of the shown org, which holds the state of the update.
pub struct ShownShell(pub WeakEntity<AppShell>);

impl Global for ShownShell {}

pub fn install(cx: &mut App) {
    cx.set_global(AppControl {
        quit,
        update,
        settings,
        set_setting,
    });
}

const THEME: &str = "theme";
const LANGUAGE: &str = "language";
const SYSTEM_THEME: &str = "system";

fn theme_word(theme: ThemeChoice) -> &'static str {
    match theme {
        ThemeChoice::FollowOperatingSystem => SYSTEM_THEME,
        other => other.key(),
    }
}

fn theme_of(word: &str) -> Option<ThemeChoice> {
    (ThemeChoice::ALL.into_iter()).find(|theme| theme_word(*theme) == word)
}

fn language_of(code: &str) -> Option<LocalePreference> {
    Some(LocalePreference::from_stored(code)).filter(|language| language.key() == code)
}

fn settings(cx: &App) -> Vec<(&'static str, String)> {
    let theme = theme_word(active_appearance::current(cx).theme);
    let language = active_locale::current_preference(cx).key();
    vec![(THEME, theme.to_owned()), (LANGUAGE, language.to_owned())]
}

fn set_setting(key: &str, value: &str, store: &Store, cx: &mut App) -> bool {
    match key {
        THEME => {
            let Some(theme) = theme_of(value) else {
                return false;
            };
            active_appearance::set_theme(theme, store, cx);
        }
        LANGUAGE => {
            let Some(language) = language_of(value) else {
                return false;
            };
            active_locale::set_preference(language, store, cx);
        }
        _ => return false,
    }
    true
}

fn soon(cx: &App, run: impl FnOnce(&mut App) + 'static) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(ANSWER_TIME).await;
        cx.update(run);
    })
    .detach();
}

fn quit(cx: &mut App) -> &'static str {
    let asks = quit::would_ask(cx);
    soon(cx, |cx| quit::request(QuitFrom::MainWindow, cx));
    if asks { "asking" } else { "quitting" }
}

fn update(cx: &mut App) -> Result<&'static str, &'static str> {
    let shell = (cx.try_global::<ShownShell>()).and_then(|shell| shell.0.upgrade());
    if let Some(shell) = shell {
        match shell.read(cx).update_status() {
            UpdateStatus::Installing => return Ok("installing"),
            UpdateStatus::Ready if crate::loaded_orgs::call_holder(cx).is_some() => {
                return Err("an update is ready, but a call is running");
            }
            UpdateStatus::Ready => {
                soon(cx, move |cx| {
                    shell.update(cx, |shell, cx| shell.restart_into_update(cx));
                });
                return Ok("installing");
            }
            UpdateStatus::UpToDate | UpdateStatus::Failed(_) => {}
        }
    }
    if app_base::version::release_tag().is_none() || !crate::linux_update::checks_releases() {
        return Err("no update is ready, and this build does not look for one");
    }
    crate::main_window::show(cx);
    cx.defer(|cx| crate::linux_update::check(true, cx));
    Ok("checking")
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    #[test]
    fn only_known_themes_and_languages_are_taken() {
        for theme in super::ThemeChoice::ALL {
            assert_eq!(super::theme_of(super::theme_word(theme)), Some(theme));
        }
        assert_eq!(super::theme_of("pink"), None);
        for code in ["auto", "en", "de"] {
            assert_eq!(
                super::language_of(code).map(|found| found.key()),
                Some(code)
            );
        }
        assert_eq!(super::language_of("xx"), None);
    }

    #[gpui_kit::test]
    fn a_build_without_a_release_says_that_it_has_no_update(cx: &mut TestAppContext) {
        assert!(cx.update(super::update).is_err());
    }
}
