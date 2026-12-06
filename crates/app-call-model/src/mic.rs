use calling::{MicSettings, NoiseMode};
use store::Store;

const META_KEY: &str = "call_mic";

pub fn load_mic(store: &Store) -> MicSettings {
    store
        .meta(META_KEY)
        .ok()
        .flatten()
        .map(|text| parse(&text))
        .unwrap_or_default()
}

pub fn save_mic(store: &Store, settings: MicSettings) {
    let _ = store.set_meta(META_KEY, &serialize(settings));
}

/// `noise` keeps its old key and its old `off` value, so an older build still reads the switch.
fn serialize(settings: MicSettings) -> String {
    format!(
        "noise={}\nnoise_mode={}\ngain={}\nmusic={}",
        if settings.noise_suppression {
            "on"
        } else {
            "off"
        },
        settings.noise_mode.key(),
        settings.auto_gain,
        settings.music_mode
    )
}

/// Before the gain switch, `noise` held one level: `auto` (DeepFilterNet), `low` (WebRTC noise
/// suppression) or `off`, and `off` also turned gain control off. Every old value now means gain
/// control on, the Teams default; `auto` and `low` both mean "Background noise only".
fn parse(text: &str) -> MicSettings {
    let mut settings = MicSettings::default();
    for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
        match key {
            "noise" => match value {
                "on" | "auto" | "low" => settings.noise_suppression = true,
                "off" => settings.noise_suppression = false,
                _ => {}
            },
            "noise_mode" => settings.noise_mode = NoiseMode::from_key(value).unwrap_or_default(),
            "gain" => settings.auto_gain = value != "false",
            "music" => settings.music_mode = value == "true",
            _ => {}
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(auto_gain: bool, noise_suppression: bool, music_mode: bool) -> MicSettings {
        MicSettings {
            auto_gain,
            noise_suppression,
            noise_mode: NoiseMode::BackgroundNoiseOnly,
            music_mode,
        }
    }

    #[test]
    fn every_combination_round_trips() {
        for auto_gain in [false, true] {
            for noise_suppression in [false, true] {
                for music_mode in [false, true] {
                    let settings = mic(auto_gain, noise_suppression, music_mode);
                    assert_eq!(parse(&serialize(settings)), settings);
                }
            }
        }
    }

    #[test]
    fn old_off_keeps_noise_suppression_off_and_turns_gain_on() {
        assert_eq!(parse("noise=off\nmusic=false"), mic(true, false, false));
        assert_eq!(parse("noise=off\nmusic=true"), mic(true, false, true));
    }

    #[test]
    fn old_auto_and_low_become_background_noise_only_with_gain_on() {
        assert_eq!(parse("noise=auto\nmusic=false"), mic(true, true, false));
        assert_eq!(parse("noise=low\nmusic=false"), mic(true, true, false));
    }

    #[test]
    fn the_noise_switch_stays_readable_by_older_builds() {
        assert!(serialize(mic(true, false, false)).starts_with("noise=off\n"));
    }

    #[test]
    fn garbage_gives_defaults() {
        assert_eq!(parse(""), MicSettings::default());
        assert_eq!(parse("noise=loud\nmusic"), MicSettings::default());
        assert_eq!(parse("noise_mode=voice"), MicSettings::default());
    }

    #[test]
    fn persists_in_store() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load_mic(&store), MicSettings::default());
        let changed = mic(false, false, false);
        save_mic(&store, changed);
        assert_eq!(load_mic(&store), changed);
    }
}
