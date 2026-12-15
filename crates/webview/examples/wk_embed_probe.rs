//! Live WKWebView embed probe (macOS only, not shipped).
//!
//! Creates a window, embeds a WKWebView through the same EmbedHost the
//! inline video uses, places it, and spins the run loop so the shell can
//! screenshot it. The main thread does everything, like GPUI.
#![cfg(target_os = "macos")]

use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize, NSString};
use webview::{EmbedBounds, EmbedHost, EmbedSpec};

fn main() {
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.activateIgnoringOtherApps(true);

    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc::<NSWindow>(),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(880.0, 640.0)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("WK embed probe"));
    window.center();
    let content = window.contentView().expect("content view");
    let parent = (&*content as *const objc2_app_kit::NSView) as isize;

    let (embed, mut events) = EmbedHost::new()
        .open(EmbedSpec {
            parent,
            url: "https://teams.cloud.microsoft".to_owned(),
            background: 0x1b1b1f,
        })
        .expect("embed opens on the main thread");
    println!("[probe] embed open");

    let scale = window.backingScaleFactor() as f32;
    println!("[probe] scale {scale}");
    let place = |x: f32, y: f32, w: f32, h: f32| {
        embed.place(EmbedBounds::from_logical(x, y, w, h, scale), true);
    };
    place(40.0, 40.0, 800.0, 520.0);
    println!("[probe] placed 800x520 at 40,40");

    window.makeKeyAndOrderFront(None);

    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + Duration::from_secs(16);
    let mut saw_loaded = false;
    while Instant::now() < deadline {
        while let Ok(event) = events.try_recv() {
            match &event {
                webview::EmbedEvent::Loaded => {
                    saw_loaded = true;
                    println!("[probe] event Loaded");
                }
                webview::EmbedEvent::Navigated(url) => println!("[probe] event Navigated {url}"),
                other => println!("[probe] event {other:?}"),
            }
        }
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
    }
    println!("[probe] saw_loaded={saw_loaded}");
    embed.set_cutouts(vec![EmbedBounds::from_logical(
        40.0, 40.0, 800.0, 120.0, scale,
    )]);
    println!("[probe] cutout top strip applied, exiting");
    embed.close();
}
