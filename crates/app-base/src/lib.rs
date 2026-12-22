pub mod account_context;
pub mod agent_api;
pub mod agents;
pub mod app_quit;
pub mod appearance;
pub mod assets;
pub mod autostart;
pub mod avatar_image;
pub mod capabilities;
pub mod channel_files;
pub mod crash_log;
pub mod demo_cards;
pub mod demo_chart_cards;
pub mod demo_clip;
pub mod demo_gifs;
pub mod demo_input_cards;
pub mod demo_library;
pub mod demo_recap;
pub mod diagnostics;
pub mod downloads;
pub mod emoji;
pub mod emoticons;
pub mod format;
pub mod frame_log;
pub mod fuzzy;
pub mod image_clipboard;
pub mod image_view_math;
pub mod inline_image;
#[cfg(target_os = "linux")]
pub mod linux_desktop;
#[cfg(target_os = "linux")]
pub mod linux_fonts;
#[cfg(target_os = "linux")]
pub mod linux_gpu;
#[cfg(target_os = "linux")]
mod linux_idle;
#[cfg(target_os = "linux")]
pub mod linux_mic_mute;
#[cfg(locales_from_disk)]
mod locale_catalogs;
pub mod native_dumps;
pub mod notify;
pub mod open_link;
pub mod orgs;
pub mod presence_link;
pub mod read_state;
pub mod recap;
pub mod regional;
pub mod release_feed;
pub mod release_signature;
pub mod remote_image;
pub mod runtime;
pub mod schedule_time;
pub mod single_instance;
pub mod start_flags;
pub mod status_choice;
pub mod stickers;
pub mod support;
pub mod system_font;
pub mod task_dialog;
pub mod theme;
pub mod translation;
pub mod ui_locale;
pub mod updater;
pub mod user_activity;
pub mod version;
pub mod window_focus;
pub mod zoom;

pub const APP_NAME: &str = "Rusty Teams";

/// The name the desktop shows for this instance: windows, tray, toasts, autostart.
pub fn app_name() -> std::borrow::Cow<'static, str> {
    match store::account::process().name() {
        Some(account) => format!("{APP_NAME} ({account})").into(),
        None => APP_NAME.into(),
    }
}

#[cfg(not(locales_from_disk))]
rust_i18n::i18n!("locales", fallback = "en");
#[cfg(locales_from_disk)]
rust_i18n::i18n!(
    "no-embedded-locales",
    fallback = "en",
    backend = locale_catalogs::from_disk()
);
