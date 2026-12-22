//! Call and meeting windows, the pre-join screen and the calls page.

pub mod call;
pub mod views;

use app_base::{emoticons, theme};
use app_widgets::{active_appearance, i18n, window_corners};
use state::{app_state, data, notice, notify, rows};
