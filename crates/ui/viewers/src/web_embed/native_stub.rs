use gpui_kit::*;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::app_state::WebViewProfile;

pub struct Native;

impl Native {
    pub fn open(
        _profile: &WebViewProfile,
        _url: &str,
        _window: &Window,
    ) -> Option<(Native, UnboundedReceiver<String>)> {
        None
    }

    pub fn open_hosted(
        _profile: &WebViewProfile,
        _page_html: String,
        _window: &Window,
    ) -> Option<(Native, UnboundedReceiver<String>)> {
        None
    }

    pub fn post(&self, _json: String) {}

    pub fn place(
        &self,
        _bounds: Bounds<Pixels>,
        _hidden: &[Bounds<Pixels>],
        _scale: f32,
        _visible: bool,
    ) {
    }

    pub fn close(&self) {}
}
