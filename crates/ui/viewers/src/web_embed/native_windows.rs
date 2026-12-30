use std::cell::{Cell, RefCell};

use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use webview::{EmbedBounds, EmbedEvent, EmbedSpec, MainEmbed, NEW_WINDOW_KIND, embed_host};

use crate::app_state::WebViewProfile;
use crate::theme;
use app_base::task_dialog::sdk;
use app_desktop::notify::platform;

fn physical(bounds: Bounds<Pixels>, scale: f32) -> EmbedBounds {
    EmbedBounds::from_logical(
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
        scale,
    )
}

pub struct Native {
    embed: MainEmbed,
    placed: Cell<Option<(EmbedBounds, bool)>>,
    cut: RefCell<Vec<EmbedBounds>>,
}

impl Native {
    pub fn open(
        profile: &WebViewProfile,
        url: &str,
        window: &Window,
    ) -> Option<(Native, UnboundedReceiver<String>)> {
        Self::start(profile, url.to_owned(), None, window, |event| match event {
            EmbedEvent::NewWindow(target) => Some(target),
            _ => None,
        })
    }

    /// A page of a Teams app inside our host page. The receiver gives what `sdk::handle` reads.
    pub fn open_hosted(
        profile: &WebViewProfile,
        page_html: String,
        window: &Window,
    ) -> Option<(Native, UnboundedReceiver<String>)> {
        let url = sdk::host_page_url();
        Self::start(profile, url, Some(page_html), window, |event| match event {
            EmbedEvent::Message(raw) => Some(raw),
            EmbedEvent::NewWindow(url) => {
                Some(serde_json::json!({"kind": NEW_WINDOW_KIND, "url": url}).to_string())
            }
            _ => None,
        })
    }

    pub fn post(&self, json: String) {
        self.embed.post(json);
    }

    fn start(
        profile: &WebViewProfile,
        url: String,
        page_html: Option<String>,
        window: &Window,
        read: impl Fn(EmbedEvent) -> Option<String> + Send + 'static,
    ) -> Option<(Native, UnboundedReceiver<String>)> {
        let parent = platform::native_handle(window)?;
        let host = embed_host(&profile.user_data_folder, profile.os_sso);
        let (embed, mut events) = host.open(EmbedSpec {
            parent,
            url,
            background: theme::background_hex(),
            page_html,
        })?;
        let (opened, texts) = unbounded_channel();
        std::thread::spawn(move || {
            while let Some(event) = events.blocking_recv() {
                if matches!(event, EmbedEvent::Closed) {
                    break;
                }
                if let Some(text) = read(event) {
                    let _ = opened.send(text);
                }
            }
        });
        let native = Native {
            embed,
            placed: Cell::new(None),
            cut: RefCell::new(Vec::new()),
        };
        Some((native, texts))
    }

    pub fn place(
        &self,
        bounds: Bounds<Pixels>,
        hidden: &[Bounds<Pixels>],
        scale: f32,
        visible: bool,
    ) {
        let cut: Vec<EmbedBounds> = hidden.iter().map(|part| physical(*part, scale)).collect();
        if *self.cut.borrow() != cut {
            self.embed.set_cutouts(cut.clone());
            *self.cut.borrow_mut() = cut;
        }
        let placement = (physical(bounds, scale), visible);
        if self.placed.get() != Some(placement) {
            self.placed.set(Some(placement));
            self.embed.place(placement.0, placement.1);
        }
    }

    pub fn close(&self) {
        self.embed.close();
    }
}
