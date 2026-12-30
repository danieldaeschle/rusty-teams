use std::sync::Arc;

pub use chatsvc::DialogLength;
use gpui_kit::*;

use crate::backend::Engine;
use crate::card_state::CardScope;
use crate::runtime;
use teams_core::DialogIdentity;

#[cfg(windows)]
pub mod hosted;
#[cfg(windows)]
use app_base::task_dialog::sdk;

pub(crate) async fn fetch_identity(engine: Option<Arc<Engine>>) -> DialogIdentity {
    let empty = DialogIdentity {
        user_id: String::new(),
        display_name: String::new(),
        tenant_id: String::new(),
    };
    let Some(engine) = engine else {
        return empty;
    };
    let lookup = runtime::spawn(async move { engine.dialog_identity().await.ok() });
    lookup.await.ok().flatten().unwrap_or(empty)
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq)]
pub struct UrlDialog {
    pub title: String,
    pub url: String,
    pub fallback_url: String,
    pub width: DialogLength,
    pub height: DialogLength,
    pub app_id: String,
    pub bot_id: String,
    pub scope: CardScope,
    pub web_application_resource: Option<String>,
    pub valid_domains: Vec<String>,
    /// The app and bot that opened the dialog; its submit goes to them.
    pub recipient: Option<(teams_core::ChatApp, String)>,
    pub app_name: Option<String>,
    pub app_icon: Option<String>,
    /// The dialog rates the answer of a bot.
    pub feedback: Option<teams_core::BotReaction>,
}

/// What the main window draws around an open URL dialog, like Teams: the app's icon and
/// name over the dialog's title. The page itself is a WebView2 embed in the panel's body.
#[derive(Debug, Clone, PartialEq)]
pub struct UrlDialogFrame {
    pub id: u64,
    pub app_name: Option<String>,
    pub app_icon: Option<String>,
    pub title: String,
    pub width: DialogLength,
    pub height: DialogLength,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlDialogNext {
    Close,
    Navigate {
        url: String,
        width: DialogLength,
        height: DialogLength,
    },
}

#[cfg(windows)]
pub fn open_url_dialog(
    dialog: UrlDialog,
    host: Option<Arc<webview::WebViewTransport>>,
    engine: Option<Arc<Engine>>,
    window: Option<AnyWindowHandle>,
    state: Entity<crate::app_state::AppState>,
    cx: &mut App,
) {
    hosted::open(dialog, host, engine, window, state, cx);
}

#[cfg(not(windows))]
pub fn open_url_dialog(dialog: UrlDialog, _engine: Option<Arc<Engine>>, cx: &mut App) {
    app_base::open_link::open_url(cx, &dialog.fallback_url);
}
