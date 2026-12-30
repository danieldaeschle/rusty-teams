//! Adaptive cards and the task dialog that shows one.

pub mod views;

use app_ui_kit::{render, theme, window_corners};
use app_widgets::i18n;
#[cfg(test)]
use state::card_actions;
use state::{app_state, card_inputs, card_state, notice, task_dialog};
