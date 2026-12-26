//! Settings of the app rather than of one org. A guest org's cache keeps its chats and their
//! state; these keys read and write the home org's cache, so the theme, devices, notifications
//! and the rest stay the same whichever org the window shows.

use std::sync::Arc;

use crate::store::Store;

const KEYS: &[&str] = &[
    "agents.acp_agents",
    "agents.destinations",
    "agents.settings",
    "agents.token",
    "app_icon",
    "appearance.rail_order",
    "appearance.settings",
    "ask_where_to_save_files",
    "away_after_minutes",
    "chat.channel_post_order",
    "chat.message_actions_on_right_click",
    "chat.message_status_icons",
    "color_scheme",
    "compose.markdown_mode",
    "confirm_quit_in_call",
    "diagnostics_enabled",
    "external_browser",
    "linux.install.dont_ask",
    "main_window_bounds",
    "mcp.settings",
    "mcp_servers",
    "notifications.settings",
    "notify_paused_until",
    "notify_weekly_pause",
    "office_files_open_in",
    "prejoin_options",
    "regional.format",
    "shortcuts",
    "sidebar.quick_view.drafts",
    "sidebar.quick_view.mentions",
    "sidebar.quick_view.saved",
    "spellcheck.enabled",
    "spellcheck.languages",
    "spellcheck.words",
    "startup.open_in_background",
    "translation_languages",
    "translation_languages_at",
    "translation_settings",
    "ui.app_bar_auto_collapse",
    "ui.locale",
    "ui.reopen_last_view",
    "updates.enabled",
    "updates.nightly",
];
const PREFIX: &str = "call_";
/// People of the org's own directory.
const ORG_KEYS: &[&str] = &["call_speed_dial"];

pub(crate) fn is_app_setting(key: &str) -> bool {
    KEYS.contains(&key) || (key.starts_with(PREFIX) && !ORG_KEYS.contains(&key))
}

impl Store {
    /// Makes this guest org's cache read and write the app's settings in `home`.
    pub fn take_app_settings_from(&self, home: Arc<Store>) {
        let _ = self.app_settings.set(home);
    }

    pub(crate) fn app_settings_store(&self, key: &str) -> Option<&Store> {
        self.app_settings
            .get()
            .filter(|_| is_app_setting(key))
            .map(Arc::as_ref)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::store::Store;

    #[test]
    fn a_guest_cache_keeps_its_chat_state_and_shares_the_app_settings() {
        let home = Arc::new(Store::open_in_memory().unwrap());
        let guest = Store::open_in_memory().unwrap();
        guest.take_app_settings_from(home.clone());
        guest.set_meta("appearance.settings", "dark").unwrap();
        guest.set_meta("call_mic", "usb").unwrap();
        guest
            .set_meta("office_files_open_in", "desktop_app")
            .unwrap();
        guest.set_meta("call_speed_dial", "guest people").unwrap();
        guest.set_meta("me_user_id", "guest-me").unwrap();
        assert_eq!(
            home.meta("appearance.settings").unwrap().as_deref(),
            Some("dark")
        );
        assert_eq!(guest.meta("call_mic").unwrap().as_deref(), Some("usb"));
        assert_eq!(home.meta("call_mic").unwrap().as_deref(), Some("usb"));
        assert_eq!(
            home.meta("office_files_open_in").unwrap().as_deref(),
            Some("desktop_app")
        );
        assert_eq!(home.meta("call_speed_dial").unwrap(), None);
        assert_eq!(home.meta("me_user_id").unwrap(), None);
        assert_eq!(
            guest.meta("me_user_id").unwrap().as_deref(),
            Some("guest-me")
        );
    }

    #[test]
    fn app_settings_that_belong_together_are_saved_in_the_home_cache_or_not_at_all() {
        let home = Arc::new(Store::open_in_memory().unwrap());
        let guest = Store::open_in_memory().unwrap();
        guest.take_app_settings_from(home.clone());
        let pairs = [("agents.settings", "new"), ("agents.acp_agents", "new")];
        guest.set_metas(&pairs).unwrap();
        for (key, value) in pairs {
            assert_eq!(home.meta(key).unwrap().as_deref(), Some(value));
        }
        let sql = "CREATE TRIGGER refuse BEFORE UPDATE ON meta WHEN NEW.key = 'agents.acp_agents'
                   BEGIN SELECT RAISE(ABORT, 'refused'); END;";
        home.lock().unwrap().execute_batch(sql).unwrap();
        let newer = [("agents.settings", "newer"), ("agents.acp_agents", "newer")];
        assert!(guest.set_metas(&newer).is_err());
        assert_eq!(
            home.meta("agents.settings").unwrap().as_deref(),
            Some("new")
        );
    }
}
