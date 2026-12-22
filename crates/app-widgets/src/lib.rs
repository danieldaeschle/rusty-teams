//! Pieces that several features draw or bind and that read `AppState`. Widgets without it live in `app-ui-kit`.

pub mod active_appearance;
pub mod active_locale;
pub mod i18n;
pub mod keyboard_layout;
pub mod main_window;
pub mod nav_history;
pub mod views;
pub mod window_corners;

pub use state::*;
