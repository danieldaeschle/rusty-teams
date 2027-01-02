//! Settings of the app rather than of one org. A guest org's cache keeps its chats and their
//! state; these keys read and write the home org's cache, so the theme, devices, notifications
//! and the rest stay the same whichever org the window shows.

use std::sync::Arc;

use crate::store::Store;

const KEYS: &[&str] = &[
    "agents.settings",
    "agents.token",
    "app_icon",
    "appearance.pinned_orgs",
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
    "sidebar.mark_all_read.dont_ask",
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
/// What agents may read and with which key: that belongs to the account it was allowed for.
const ACCOUNT_KEYS: &[&str] = &[
    "agents.settings",
    "agents.token",
    "mcp.settings",
    "mcp_servers",
];
/// People of the org's own directory.
const ORG_KEYS: &[&str] = &["call_speed_dial"];

/// Where a cache reads and writes the settings of the app.
pub(crate) struct AppSettings {
    home: Arc<Store>,
    /// Another account beside the first one, not a guest org: it has [`ACCOUNT_KEYS`] of its own.
    other_account: bool,
}

pub(crate) fn is_app_setting(key: &str) -> bool {
    KEYS.contains(&key) || (key.starts_with(PREFIX) && !ORG_KEYS.contains(&key))
}

impl Store {
    /// Makes this guest org's cache read and write the app's settings in `home`.
    pub fn take_app_settings_from(&self, home: Arc<Store>) {
        let _ = self.app_settings.set(AppSettings {
            home,
            other_account: false,
        });
    }

    /// Makes this account's cache read and write the app's settings in the one of the `first`
    /// account. What agents may do stays apart: access to one account opens no other one.
    pub fn share_app_settings_with(&self, first: Arc<Store>) {
        let _ = self.app_settings.set(AppSettings {
            home: first,
            other_account: true,
        });
    }

    /// Copies the app's settings into `next`, the cache that keeps them once this one is gone.
    pub fn hand_app_settings_to(&self, next: &Store) -> crate::Result<()> {
        let settings: Vec<(String, String)> = {
            let connection = self.read()?;
            let mut rows = connection.prepare("SELECT key, value FROM meta")?;
            let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let connection = next.lock()?;
        for (key, value) in settings {
            if is_app_setting(&key) && !ACCOUNT_KEYS.contains(&key.as_str()) {
                connection.execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    rusqlite::params![key, value],
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn app_settings_store(&self, key: &str) -> Option<&Store> {
        self.app_settings
            .get()
            .filter(|settings| {
                is_app_setting(key) && !(settings.other_account && ACCOUNT_KEYS.contains(&key))
            })
            .map(|settings| settings.home.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::store::Store;

    #[test]
    fn the_next_account_keeps_the_app_settings_and_no_agent_access() {
        let first = Arc::new(Store::open_in_memory().unwrap());
        let next = Store::open_in_memory().unwrap();
        next.take_app_settings_from(first.clone());
        first.set_meta("appearance.settings", "dark").unwrap();
        first.set_meta("agents.token", "secret").unwrap();
        first.set_meta("me_user_id", "first").unwrap();
        first.hand_app_settings_to(&next).unwrap();
        let kept = |key| {
            let connection = next.read().unwrap();
            connection
                .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                    row.get::<_, String>(0)
                })
                .ok()
        };
        assert_eq!(kept("appearance.settings").as_deref(), Some("dark"));
        assert_eq!(kept("agents.token"), None);
        assert_eq!(kept("me_user_id"), None);
    }

    #[test]
    fn another_account_shares_the_app_settings_but_not_what_agents_may_do() {
        let first = Arc::new(Store::open_in_memory().unwrap());
        for key in super::ACCOUNT_KEYS {
            first.set_meta(key, "of the first account").unwrap();
        }
        let second = Arc::new(Store::open_in_memory().unwrap());
        second.share_app_settings_with(first.clone());
        let guest = Store::open_in_memory().unwrap();
        guest.take_app_settings_from(second.clone());
        for key in super::ACCOUNT_KEYS {
            assert_eq!(second.meta(key).unwrap(), None, "{key}");
            assert_eq!(guest.meta(key).unwrap(), None, "{key}");
            guest.set_meta(key, "of the second account").unwrap();
            let kept = |store: &Store| store.meta(key).unwrap().unwrap();
            assert_eq!(kept(&second), "of the second account", "{key}");
            assert_eq!(kept(&first), "of the first account", "{key}");
        }
        guest.set_meta("appearance.settings", "dark").unwrap();
        let theme = |store: &Store| store.meta("appearance.settings").unwrap();
        assert_eq!(theme(&first).as_deref(), Some("dark"));
        assert_eq!(theme(&second).as_deref(), Some("dark"));
    }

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
}
