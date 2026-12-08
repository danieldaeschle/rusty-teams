pub use app_base::ui_locale::{tr, tr_args, tr_with};

/// Serialises tests that set the global UI language (`rust_i18n` keeps one locale per process).
#[cfg(test)]
pub(crate) fn locale_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::{apply_locale, tr};

    use super::locale_test_lock;

    #[test]
    fn ui_locale_settings_common_actions() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("common.cancel"), "Abbrechen");
        apply_locale("en");
        assert_eq!(tr("settings.nav.general"), "General");
    }

    #[test]
    fn ui_locale_chrome_rail_and_nav_keys() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("rail.activity"), "Activity");
        assert_eq!(tr("rail.chat"), "Chat");
        assert_eq!(
            tr("settings.nav.notifications"),
            "Notifications and activity"
        );
        apply_locale("de");
        assert_eq!(tr("rail.calendar"), "Kalender");
        assert_eq!(tr("common.save"), "Speichern");
    }

    #[test]
    fn ui_locale_calls_page_keys_resolve_in_de() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("calls.page.title"), "Anrufe");
        assert_eq!(tr("auth.sign_in"), "Anmelden");
    }

    #[test]
    fn ui_locale_chat_sidebar_and_filters_in_de() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("sidebar.pinned"), "Angepinnt");
        assert_eq!(tr("sidebar.filter.no_matches"), "Keine Treffer gefunden.");
        assert_eq!(tr("sidebar.pill.meetings"), "Besprechungschats");
    }

    #[test]
    fn ui_locale_call_chrome_in_de() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("calls.chrome.stop_sharing"), "Freigabe beenden");
        assert_eq!(tr("calls.prejoin.join_now"), "Jetzt beitreten");
    }

    #[test]
    fn ui_locale_calendar_meeting_dialog_in_de() {
        let _guard = locale_test_lock();
        apply_locale("de");
        assert_eq!(tr("calls.meeting.new_title"), "Neue Besprechung");
        assert_eq!(
            tr("calls.meeting.teams_link_added"),
            "Teams-Besprechungslink wird hinzugefügt"
        );
    }

    #[test]
    fn ui_locale_settings_help_keys() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("settings.nav.help"), "Help");
        assert_eq!(tr("settings.help.create_bundle_button"), "Create");
        assert_eq!(tr("settings.help.logs_path"), "Logs root");
        assert_eq!(tr("settings.help.bundles_path"), "Support packages");
        assert_eq!(
            tr("settings.help.packages_empty"),
            "No support packages yet"
        );
        assert_eq!(tr("settings.help.copy_path_tooltip"), "Copy path");
        assert_eq!(tr("settings.help.debug_logging"), "Debug logging");
        apply_locale("de");
        assert_eq!(tr("settings.nav.help"), "Hilfe");
        assert_eq!(tr("settings.help.create_bundle_button"), "Erstellen");
        assert_eq!(tr("settings.help.logs_path"), "Log-Root");
        assert_eq!(tr("settings.help.bundles_path"), "Support-Pakete");
        assert_eq!(
            tr("settings.help.packages_empty"),
            "Noch keine Support-Pakete"
        );
        assert_eq!(tr("settings.help.copy_path_tooltip"), "Pfad kopieren");
        assert_eq!(tr("settings.help.debug_logging"), "Debug-Protokollierung");
        assert!(tr("settings.help.detail").contains("Support-Paket"));
    }

    #[test]
    fn ui_locale_auth_splash_keys() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(
            tr("auth.splash.opening_browser"),
            "Opening the browser for sign-in…"
        );
        apply_locale("de");
        assert!(tr("auth.splash.awaiting_browser").contains("Browser"));
    }

    #[test]
    fn ui_locale_calendar_peek_keys_en_de() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("calendar.peek.email_organizer"), "Email organizer");
        assert_eq!(tr("calendar.peek.series"), "Series");
        apply_locale("de");
        assert_eq!(
            tr("calendar.peek.email_organizer"),
            "E-Mail an den Organisator"
        );
        assert_eq!(
            tr("calendar.peek.teams_meeting"),
            "Microsoft Teams-Besprechung"
        );
        assert_eq!(tr("calendar.peek.google_meet"), "Google Meet");
        assert_eq!(tr("calendar.peek.accept"), "Annehmen");
    }

    #[test]
    fn ui_locale_settings_calendar_connect_keys() {
        let _guard = locale_test_lock();
        apply_locale("en");
        assert_eq!(tr("settings.calendar.connect_button"), "Connect Google");
        apply_locale("de");
        assert_eq!(tr("settings.calendar.connect_button"), "Google verbinden");
        assert_eq!(
            tr("settings.calendar.not_in_build"),
            "Google Kalender ist in diesem Build nicht enthalten."
        );
        assert_eq!(
            tr("settings.calendar.google_client_status_own"),
            "Eigener Client"
        );
        assert!(tr("settings.calendar.google_client_guide_5").contains("«Google verbinden»"));
    }
}
