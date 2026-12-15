use std::sync::Arc;

use gpui_kit::*;

use crate::backend::Engine;
use crate::card_state::CardScope;

#[cfg(any(windows, target_os = "macos"))]
pub mod hosted;
#[cfg(any(windows, target_os = "macos"))]
use app_base::task_dialog::sdk;

#[cfg(any(windows, target_os = "macos"))]
pub use hosted::install_host;

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub struct UrlDialog {
    pub title: String,
    pub url: String,
    pub fallback_url: String,
    pub width: u32,
    pub height: u32,
    pub app_id: String,
    pub bot_id: String,
    pub scope: CardScope,
    pub web_application_resource: Option<String>,
    pub valid_domains: Vec<String>,
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlDialogNext {
    Close,
    Navigate {
        url: String,
        width: u32,
        height: u32,
    },
}

#[cfg(any(windows, target_os = "macos"))]
pub fn open_url_dialog(dialog: UrlDialog, engine: Option<Arc<Engine>>, cx: &mut App) {
    hosted::open(dialog, engine, cx);
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn open_url_dialog(dialog: UrlDialog, _engine: Option<Arc<Engine>>, cx: &mut App) {
    app_base::open_link::open_url(cx, &dialog.fallback_url);
}
