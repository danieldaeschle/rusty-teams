#[cfg(any(windows, target_os = "macos", test))]
mod cdp_failure;
#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod embed;
#[cfg(any(windows, target_os = "macos"))]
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
#[cfg(any(windows, target_os = "macos", test))]
mod park;
#[cfg(any(windows, target_os = "macos", test))]
mod sign_in;
#[cfg(any(windows, test))]
mod sleep;
#[cfg(any(windows, target_os = "macos"))]
mod transport;
#[cfg(any(target_os = "macos", test))]
mod wk_script;

#[cfg(windows)]
pub use dialog::{DialogEvent, DialogHandle, DialogMode, DialogSpec, NEW_WINDOW_KIND};
#[cfg(windows)]
pub use embed::{EmbedEvent, EmbedSpec};
pub use geometry::{EmbedBounds, local_cutouts};
#[cfg(windows)]
pub use host::{HostConfig, start};
#[cfg(target_os = "macos")]
pub use host_macos::{HostConfig, remove_stores, start};
#[cfg(windows)]
pub use main_embed::{EmbedHost, MainEmbed, embed_host};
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
