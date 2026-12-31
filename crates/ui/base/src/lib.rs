pub mod accounts;
pub mod app_icon;
pub mod app_quit;
pub mod autostart;
pub mod avatar_image;
pub mod crash_log;
pub mod diagnostics;
pub mod downloads;
pub mod format;
pub mod frame_log;
pub mod fuzzy;
pub mod graphics_wake;
pub mod image_clipboard;
pub mod image_view_math;
pub mod inline_image;
#[cfg(windows)]
pub mod installed_app;
pub mod link_handler;
#[cfg(target_os = "linux")]
pub mod linux_certificates;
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
pub mod month_grid;
pub mod native_dumps;
pub mod open_link;
pub mod orgs;
pub mod os_version;
mod peer_user;
pub mod print_page;
pub mod regional;
#[cfg(windows)]
mod registry;
pub mod release_feed;
pub mod release_signature;
pub mod repository;
pub mod rich_clipboard;
pub mod runtime;
pub mod schedule_time;
pub mod shell_console;
pub mod start_flags;
pub mod support;
pub mod task_dialog;
pub mod ui_locale;
pub mod updater;
pub mod user_activity;
pub mod version;
pub mod wake;
pub mod wifi;
pub mod window_focus;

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
