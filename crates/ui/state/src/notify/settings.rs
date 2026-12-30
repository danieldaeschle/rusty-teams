use store::Store;

use super::rules::{Corner, Settings, Stay, ToastSize};
use super::sounds::{AlertSound, Ringtone, RingtoneAssignments, RingtoneCallType};

const META_KEY: &str = "notifications.settings";
const RINGTONE_PREFIX: &str = "ringtone.";

pub fn load(store: &Store) -> Settings {
    store
        .meta(META_KEY)
        .ok()
        .flatten()
        .map(|text| parse(&text))
        .unwrap_or_default()
}

pub fn save(store: &Store, settings: &Settings) {
    let _ = store.set_meta(META_KEY, &serialize(settings));
}

fn serialize(settings: &Settings) -> String {
    let lines = items(settings).into_iter();
    lines
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `settings` with one of its [`items`] changed. None for an unknown key or a value it cannot have.
pub fn changed(settings: &Settings, key: &str, value: &str) -> Option<Settings> {
    let mut items = items(settings);
    items.iter_mut().find(|(known, _)| known == key)?.1 = value.to_owned();
    let text: Vec<String> = (items.iter())
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let changed = Settings {
        account: settings.account.clone(),
        ..parse(&text.join("\n"))
    };
    // A value that does not exist was left out or replaced.
    (self::items(&changed) == items).then_some(changed)
}

/// Every setting of this device by its key, with its value as text.
pub fn items(settings: &Settings) -> Vec<(String, String)> {
    let sounds = &settings.sounds;
    let ringtones = RingtoneCallType::ALL.map(|call_type| {
        (
            format!("{RINGTONE_PREFIX}{}", call_type.name()),
            sounds.ringtones.get(call_type).name().to_owned(),
        )
    });
    [
        ("all_off".to_owned(), settings.all_off.to_string()),
        ("in_app_only".to_owned(), settings.in_app_only.to_string()),
        ("sound".to_owned(), sounds.notification_sound.to_string()),
        (
            "sound_type".to_owned(),
            sounds.notification_sound_type.name().to_owned(),
        ),
        ("urgent_sound".to_owned(), sounds.urgent_sound.to_string()),
        (
            "urgent_sound_type".to_owned(),
            sounds.urgent_sound_type.name().to_owned(),
        ),
        (
            "call_sound".to_owned(),
            sounds.call_and_meeting_sound.to_string(),
        ),
        (
            "sound_when_busy".to_owned(),
            sounds.sound_when_busy.to_string(),
        ),
        ("corner".to_owned(), settings.corner.key().to_owned()),
        ("display_time".to_owned(), settings.stay.key()),
        ("size".to_owned(), settings.size.key().to_owned()),
        ("taskbar_flash".to_owned(), settings.flash.to_string()),
        (
            "system_notifications".to_owned(),
            settings.system_notifications.to_string(),
        ),
        ("unread_badge".to_owned(), settings.unread_badge.to_string()),
        ("show_in_tray".to_owned(), settings.show_in_tray.to_string()),
        (
            "close_to_tray".to_owned(),
            settings.close_to_tray.to_string(),
        ),
        (
            "mute_in_calls".to_owned(),
            settings.mute_in_calls.to_string(),
        ),
        (
            "use_teams_sound".to_owned(),
            settings.use_teams_sound.to_string(),
        ),
    ]
    .into_iter()
    .chain(ringtones)
    .collect()
}

fn parse(text: &str) -> Settings {
    let mut settings = Settings::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let flag = value == "true";
        let sounds = &mut settings.sounds;
        match key {
            "sound" => sounds.notification_sound = flag,
            "sound_type" => set_alert_sound(&mut sounds.notification_sound_type, value),
            "urgent_sound" => sounds.urgent_sound = flag,
            "urgent_sound_type" => set_alert_sound(&mut sounds.urgent_sound_type, value),
            "call_sound" => sounds.call_and_meeting_sound = flag,
            "sound_when_busy" => sounds.sound_when_busy = flag,
            "all_off" => settings.all_off = flag,
            "in_app_only" => settings.in_app_only = flag,
            "corner" => settings.corner = Corner::from_key(value).unwrap_or_default(),
            "display_time" => settings.stay = Stay::from_key(value).unwrap_or_default(),
            "size" => settings.size = ToastSize::from_key(value).unwrap_or_default(),
            "taskbar_flash" => settings.flash = flag,
            "system_notifications" => settings.system_notifications = flag,
            "unread_badge" => settings.unread_badge = flag,
            "show_in_tray" => settings.show_in_tray = flag,
            "close_to_tray" => settings.close_to_tray = flag,
            "mute_in_calls" => settings.mute_in_calls = flag,
            "use_teams_sound" => settings.use_teams_sound = flag,
            _ => set_ringtone(&mut sounds.ringtones, key, value),
        }
    }
    settings
}

fn set_alert_sound(target: &mut AlertSound, value: &str) {
    if let Some(sound) = AlertSound::from_name(value) {
        *target = sound;
    }
}

fn set_ringtone(ringtones: &mut RingtoneAssignments, key: &str, value: &str) {
    let call_type = key
        .strip_prefix(RINGTONE_PREFIX)
        .and_then(RingtoneCallType::from_name);
    if let (Some(call_type), Some(ringtone)) = (call_type, Ringtone::from_name(value)) {
        ringtones.set(call_type, ringtone);
    }
}

#[cfg(test)]
mod tests {
    use super::super::sound_settings::SoundSettings;
    use super::*;

    #[test]
    fn round_trips_every_field() {
        let settings = Settings {
            all_off: true,
            in_app_only: true,
            account: Default::default(),
            corner: Corner::TopLeft,
            stay: Stay::Seconds(300),
            size: ToastSize::Compact,
            flash: false,
            system_notifications: !Settings::default().system_notifications,
            unread_badge: false,
            show_in_tray: false,
            close_to_tray: false,
            mute_in_calls: true,
            use_teams_sound: false,
            sounds: SoundSettings {
                notification_sound: false,
                notification_sound_type: AlertSound::Ping,
                urgent_sound: false,
                urgent_sound_type: AlertSound::Alarm,
                call_and_meeting_sound: false,
                sound_when_busy: false,
                ringtones: RingtoneAssignments {
                    regular: Ringtone::Bop,
                    delegate: Ringtone::WishGranted,
                    ..Default::default()
                },
            },
        };
        assert_eq!(parse(&serialize(&settings)), settings);
    }

    #[test]
    fn use_teams_sound_defaults_on_and_falls_back_when_os_notifications_are_off() {
        let defaults = parse("");
        assert!(defaults.use_teams_sound);
        assert!(defaults.plays_teams_notification_sound());
        let mut os_sound = parse("use_teams_sound=false\nin_app_only=false");
        assert!(!os_sound.use_teams_sound);
        assert_eq!(
            os_sound.plays_teams_notification_sound(),
            !cfg!(target_os = "linux")
        );
        os_sound.in_app_only = true;
        assert!(os_sound.plays_teams_notification_sound());
    }

    #[test]
    fn in_app_only_takes_priority_without_losing_the_badge_or_native_preference() {
        let mut settings = parse("system_notifications=true\nin_app_only=true\nunread_badge=true");
        assert!(!settings.use_system_notifications());
        assert!(settings.unread_badge);
        settings.in_app_only = false;
        assert!(settings.use_system_notifications());
    }

    #[test]
    fn badges_are_independent_of_banner_delivery() {
        let old = parse("all_off=true");
        assert!(old.unread_badge);
        assert_eq!(old.system_notifications, cfg!(target_os = "linux"));
        let settings = parse("system_notifications=false\nunread_badge=true");
        assert!(!settings.system_notifications);
        assert!(settings.unread_badge);
    }

    #[test]
    fn old_flash_key_is_ignored() {
        assert!(parse("flash=false").flash);
        assert!(!parse("taskbar_flash=false").flash);
    }

    #[test]
    fn the_old_synthesized_ringtone_key_is_ignored() {
        assert_eq!(parse("ringtone=chime"), Settings::default());
        assert_eq!(
            parse("mentions_only=true\npreview=false"),
            Settings::default()
        );
    }

    #[test]
    fn empty_or_garbage_gives_defaults() {
        assert_eq!(parse(""), Settings::default());
        assert_eq!(parse("junk\ncorner=nowhere"), Settings::default());
    }

    #[test]
    fn one_setting_is_changed_by_its_key() {
        let settings = Settings::default();
        let quiet = changed(&settings, "all_off", "true").unwrap();
        assert!(quiet.all_off);
        assert_eq!(changed(&quiet, "all_off", "false"), Some(settings.clone()));
        let corner = changed(&settings, "corner", Corner::TopLeft.key()).unwrap();
        assert_eq!(corner.corner, Corner::TopLeft);
        for (key, value) in [
            ("all_off", "maybe"),
            ("corner", "nowhere"),
            ("display_time", "8"),
            ("size", "huge"),
            ("sound_type", "nothing"),
            ("ringtone.regular", "nothing"),
            ("unknown", "true"),
            ("sound", "true\nall_off=true"),
        ] {
            assert_eq!(changed(&settings, key, value), None, "{key}={value}");
        }
    }

    #[test]
    fn persists_in_store() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store), Settings::default());
        let mut changed = Settings::default();
        changed.sounds.notification_sound = false;
        save(&store, &changed);
        assert_eq!(load(&store), changed);
    }
}
