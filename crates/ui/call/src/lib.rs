//! Call and meeting windows, the pre-join screen and the calls page.

pub mod call;
pub mod views;

use app_base::fuzzy;
use app_ui_kit::{emoticons, theme, window_corners};
use app_widgets::{active_appearance, active_locale, i18n};
use state::{app_state, data, notice, notify, remote_image, rows};
