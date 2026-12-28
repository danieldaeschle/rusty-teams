use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use webview::{EmbedBounds, EmbedEvent, EmbedSpec, MainEmbed, shared_host};

use crate::theme;
use app_desktop::notify::platform;

pub fn configure(user_data_folder: PathBuf, os_sso: bool) {
    webview::configure_shared_host(user_data_folder, os_sso);
}

pub fn available() -> bool {
    shared_host().is_some()
}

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
    pub fn open(url: &str, window: &Window) -> Option<(Native, UnboundedReceiver<String>)> {
        let parent = platform::native_handle(window)?;
        let (embed, mut events) = shared_host()?.open(EmbedSpec {
            parent,
            url: url.to_owned(),
            background: theme::background_hex(),
            page_html: None,
        })?;
        let (opened, new_windows) = unbounded_channel();
        std::thread::spawn(move || {
            while let Some(event) = events.blocking_recv() {
                match event {
                    EmbedEvent::NewWindow(target) => {
                        let _ = opened.send(target);
                    }
                    EmbedEvent::Closed => break,
                    EmbedEvent::Navigated(_)
                    | EmbedEvent::Loaded
                    | EmbedEvent::Message(_)
                    | EmbedEvent::Escape => {}
                }
            }
        });
        let native = Native {
            embed,
            placed: Cell::new(None),
            cut: RefCell::new(Vec::new()),
        };
        Some((native, new_windows))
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
