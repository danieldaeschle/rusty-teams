//! Outlook on the web embedded in the main window of the Mail tab.
//!
//! Exists only in full Outlook mode, entered from "Open in Outlook" (a message of the native
//! inbox preview, or the inbox from the list header). Going back to the list closes it. While another tab is open it is only
//! hidden, so returning to Mail keeps the open message and draft. Where no embedded web view
//! exists (Linux, macOS), messages open in the browser instead.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::*;

use crate::inline_video::{self, Native};

struct Loaded {
    window: WindowId,
    url: String,
    native: Native,
    painted_in: Rc<Cell<u64>>,
}

#[derive(Default)]
struct MailEmbed {
    loaded: Option<Loaded>,
    frame: Rc<Cell<u64>>,
    /// A dialog or overlay drawn by the app sits where the page is; a native view would cover it.
    covered: bool,
}

impl Global for MailEmbed {}

pub fn available() -> bool {
    inline_video::available()
}

/// Closes the page and frees its web view; the next opening in the app loads it again.
pub fn unload(cx: &mut App) {
    if !cx.has_global::<MailEmbed>() {
        return;
    }
    if let Some(loaded) = cx.global_mut::<MailEmbed>().loaded.take() {
        loaded.native.close();
    }
}

pub fn set_covered(covered: bool, cx: &mut App) {
    if cx.has_global::<MailEmbed>() {
        cx.global_mut::<MailEmbed>().covered = covered;
    }
}

fn ensure_loaded(url: &str, window: &mut Window, cx: &mut App) {
    let window_id = window.window_handle().window_id();
    let state = cx.default_global::<MailEmbed>();
    if let Some(loaded) = state
        .loaded
        .as_mut()
        .filter(|loaded| loaded.window == window_id)
    {
        if loaded.url != url {
            loaded.native.navigate(url);
            loaded.url = url.to_owned();
        }
        return;
    }
    if let Some(stale) = state.loaded.take() {
        stale.native.close();
    }
    let Some((native, mut new_windows)) = Native::open(url, window) else {
        return;
    };
    // A message popped out or a link clicked inside Outlook opens in the browser, through the
    // same scheme allow-list as every other link of the app.
    cx.spawn(async move |cx| {
        while let Some(target) = new_windows.recv().await {
            cx.update(|cx| app_base::open_link::open_url(cx, &target));
        }
    })
    .detach();
    cx.global_mut::<MailEmbed>().loaded = Some(Loaded {
        window: window_id,
        url: url.to_owned(),
        native,
        painted_in: Rc::new(Cell::new(u64::MAX)),
    });
}

/// Fills its parent with Outlook showing `url` while it is painted; the first paint loads it.
pub fn slot(url: String) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            ensure_loaded(&url, window, cx);
            let Some(state) = cx.try_global::<MailEmbed>() else {
                return;
            };
            let Some(loaded) = state.loaded.as_ref() else {
                return;
            };
            loaded.painted_in.set(state.frame.get());
            loaded
                .native
                .place(bounds, &[], window.scale_factor(), !state.covered);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// Paints after the content: hides the page in a frame where its slot was not painted.
pub fn sentinel() -> impl IntoElement {
    canvas(
        |bounds, window, cx| {
            let window_id = window.window_handle().window_id();
            let Some(state) = cx.try_global::<MailEmbed>() else {
                return;
            };
            let frame = state.frame.get();
            state.frame.set(frame.wrapping_add(1));
            if let Some(loaded) = state
                .loaded
                .as_ref()
                .filter(|loaded| loaded.window == window_id && loaded.painted_in.get() != frame)
            {
                loaded
                    .native
                    .place(bounds, &[], window.scale_factor(), false);
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_0()
}
