#[cfg(any(windows, test))]
mod cdp_failure;
#[cfg(any(windows, target_os = "macos"))]
mod dialog;
#[cfg(any(windows, target_os = "macos"))]
mod embed;
#[cfg(target_os = "macos")]
mod embed_macos;
#[cfg(windows)]
mod fanout;
mod geometry;
#[cfg(windows)]
mod host;
#[cfg(windows)]
mod host_dialog;
#[cfg(target_os = "macos")]
mod host_macos;
#[cfg(windows)]
mod main_embed;
#[cfg(any(windows, test))]
mod park;
#[cfg(any(windows, test))]
mod sleep;
#[cfg(any(windows, target_os = "macos"))]
mod transport;

#[cfg(any(windows, target_os = "macos"))]
pub use dialog::{DialogEvent, DialogHandle, DialogMode, DialogSpec, NEW_WINDOW_KIND};
#[cfg(any(windows, target_os = "macos"))]
pub use embed::{EmbedEvent, EmbedSpec};
#[cfg(target_os = "macos")]
pub use embed_macos::{EmbedHost, MainEmbed};
pub use geometry::{EmbedBounds, local_cutouts};
#[cfg(windows)]
pub use host::{HostConfig, start};
#[cfg(target_os = "macos")]
pub use host_macos::{HostConfig, clear_default_website_data, start};
#[cfg(windows)]
pub use main_embed::{EmbedHost, MainEmbed};
#[cfg(any(windows, target_os = "macos"))]
pub use transport::{HostState, WebViewTransport};

#[cfg(windows)]
pub(crate) const FORWARDED_EVENTS: [&str; 2] = ["Runtime.bindingCalled", "Page.frameNavigated"];

#[cfg(windows)]
// A hidden window counts as occluded, so Chromium would otherwise throttle the Trouter keep-alive timers.
pub(crate) const BROWSER_ARGUMENTS: &str = concat!(
    "--disable-features=Translate,MediaRouter,OptimizationHints ",
    "--disable-background-networking --disable-component-update --disable-default-apps ",
    "--disable-breakpad --disable-client-side-phishing-detection --disable-gpu ",
    "--disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows",
);
