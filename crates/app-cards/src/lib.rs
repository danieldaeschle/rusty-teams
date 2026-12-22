//! Adaptive cards and the task dialog that shows one.

pub mod views;

use app_base::theme;
use app_ui_kit::render;
use app_widgets::{i18n, window_corners};
#[cfg(test)]
use state::card_actions;
use state::{app_state, card_inputs, card_state};
