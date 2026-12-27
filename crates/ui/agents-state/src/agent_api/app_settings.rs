//! The settings of `teams setting` that the shown org keeps in its own store.

use app_base::regional::{ClockPreference, Region, RegionalPrefs};
use chrono::Weekday;
use gpui_kit::Context;

use crate::app_state::AppState;

const AUTO: &str = "auto";
const CLOCKS: [(ClockPreference, &str); 3] = [
    (ClockPreference::Auto, AUTO),
    (ClockPreference::Hours24, "24h"),
    (ClockPreference::Hours12, "12h"),
];
const FIRST_DAYS: [(Option<Weekday>, &str); 4] = [
    (None, AUTO),
    (Some(Weekday::Mon), "monday"),
    (Some(Weekday::Sun), "sunday"),
    (Some(Weekday::Sat), "saturday"),
];

fn word_of<T: Copy + PartialEq>(words: &[(T, &'static str)], value: T) -> &'static str {
    words
        .iter()
        .find(|(known, _)| *known == value)
        .map_or(AUTO, |(_, word)| word)
}

fn value_of<T: Copy>(words: &[(T, &'static str)], word: &str) -> Option<T> {
    words
        .iter()
        .find(|(_, known)| *known == word)
        .map(|(value, _)| *value)
}

pub(super) fn items(state: &AppState) -> Vec<(&'static str, String)> {
    let prefs = state.regional_prefs;
    vec![
        ("region", prefs.region.map_or(AUTO, Region::code).to_owned()),
        ("clock", word_of(&CLOCKS, prefs.clock).to_owned()),
        (
            "first_day",
            word_of(&FIRST_DAYS, prefs.first_day).to_owned(),
        ),
        ("spellcheck", state.spellcheck.enabled.to_string()),
        ("markdown", state.markdown_mode.to_string()),
        (
            "actions_on_right_click",
            state.actions_on_right_click.to_string(),
        ),
        (
            "app_bar_auto_collapse",
            state.app_bar_auto_collapse.to_string(),
        ),
    ]
}

pub(super) fn value(state: &AppState, key: &str) -> Option<String> {
    let mut items = items(state).into_iter();
    items
        .find(|(known, _)| *known == key)
        .map(|(_, value)| value)
}

fn regional(prefs: RegionalPrefs, key: &str, value: &str) -> Option<RegionalPrefs> {
    Some(match key {
        "region" if value == AUTO => RegionalPrefs {
            region: None,
            ..prefs
        },
        "region" => RegionalPrefs {
            region: Some(Region::from_code(value)?),
            ..prefs
        },
        "clock" => RegionalPrefs {
            clock: value_of(&CLOCKS, value)?,
            ..prefs
        },
        "first_day" => RegionalPrefs {
            first_day: value_of(&FIRST_DAYS, value)?,
            ..prefs
        },
        _ => return None,
    })
}

/// False when the setting cannot have this value.
pub(super) fn set(
    state: &mut AppState,
    key: &str,
    value: &str,
    cx: &mut Context<AppState>,
) -> bool {
    if let Some(prefs) = regional(state.regional_prefs, key, value) {
        state.set_regional_prefs(prefs, cx);
        cx.refresh_windows();
        return true;
    }
    let Ok(on) = value.parse::<bool>() else {
        return false;
    };
    match key {
        "spellcheck" => state.set_spellcheck_enabled(on, cx),
        "markdown" => state.set_markdown_mode(on, cx),
        "actions_on_right_click" => state.set_actions_on_right_click(on, cx),
        "app_bar_auto_collapse" => state.set_app_bar_auto_collapse(on, cx),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regional_settings_take_only_what_the_settings_page_offers() {
        let prefs = RegionalPrefs::default();
        let set = |key, value| regional(prefs, key, value);
        assert_eq!(
            set("region", "ch").unwrap().region,
            Some(Region::Switzerland)
        );
        assert_eq!(set("region", AUTO), Some(prefs));
        assert_eq!(set("clock", "24h").unwrap().clock, ClockPreference::Hours24);
        assert_eq!(
            set("first_day", "monday").unwrap().first_day,
            Some(Weekday::Mon)
        );
        for (key, value) in [
            ("region", "xx"),
            ("clock", "24"),
            ("first_day", "tuesday"),
            ("spellcheck", "true"),
        ] {
            assert_eq!(set(key, value), None, "{key} {value}");
        }
    }
}
