use std::cell::{Cell, RefCell};

use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use webview::{EmbedBounds, EmbedEvent, EmbedHost, EmbedSpec, MainEmbed};

use crate::app_state::WebViewProfile;
use crate::theme;
use app_desktop::notify::platform;

thread_local! {
    /// One host per account profile, created on first use.
    static HOSTS: RefCell<Vec<(WebViewProfile, EmbedHost)>> = const { RefCell::new(Vec::new()) };
}

fn host(profile: &WebViewProfile) -> EmbedHost {
    HOSTS.with(|hosts| {
        let mut hosts = hosts.borrow_mut();
        if let Some((_, host)) = hosts.iter().find(|(known, _)| known == profile) {
            return host.clone();
        }
        // Same options as the sign-in host: WebView2 refuses a second environment with other
        // options on the same user data folder.
        let host = EmbedHost::new(profile.user_data_folder.clone(), profile.os_sso);
        hosts.push((profile.clone(), host.clone()));
        host
    })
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
    pub fn open(
        profile: &WebViewProfile,
        url: &str,
        window: &Window,
    ) -> Option<(Native, UnboundedReceiver<String>)> {
        let parent = platform::native_handle(window)?;
        let (embed, mut events) = host(profile).open(EmbedSpec {
            parent,
            url: url.to_owned(),
            background: theme::background_hex(),
        })?;
        let (opened, new_windows) = unbounded_channel();
        std::thread::spawn(move || {
            while let Some(event) = events.blocking_recv() {
                match event {
                    EmbedEvent::NewWindow(target) => {
                        let _ = opened.send(target);
                    }
                    EmbedEvent::Closed => break,
                    EmbedEvent::Navigated(_) | EmbedEvent::Loaded => {}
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
