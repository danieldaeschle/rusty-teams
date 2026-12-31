//! The small windows of a call: the sharing bar, the call while its window is minimized.
//!
//! A handle is the number macOS gives a window. That of a closed window names none any more.
//!
//! Positions are points from the top left of the first screen, as GPUI has them. AppKit counts
//! from the bottom left.

use gpui_kit::Window;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSApplication, NSScreen, NSView, NSWindow, NSWindowSharingType};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::{NativeHandle, ScreenRect, WorkArea};

pub fn call_window_handle(window: &Window) -> Option<NativeHandle> {
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // SAFETY: the view lives as long as `window`, which is borrowed here.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let number = view.window()?.windowNumber();
    (number > 0).then_some(number)
}

fn own_window(handle: NativeHandle) -> Option<Retained<NSWindow>> {
    NSApplication::sharedApplication(MainThreadMarker::new()?).windowWithWindowNumber(handle)
}

/// The height of the screen that both ways to count positions start from.
fn first_screen_height() -> Option<f64> {
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    Some(screens.firstObject()?.frame().size.height)
}

/// From the bottom left to the top left, and back.
fn flipped(rect: NSRect, first_screen_height: f64) -> NSRect {
    let top = first_screen_height - rect.origin.y - rect.size.height;
    NSRect::new(NSPoint::new(rect.origin.x, top), rect.size)
}

fn screen_rect(rect: NSRect) -> ScreenRect {
    ScreenRect {
        left: rect.origin.x.round() as i32,
        top: rect.origin.y.round() as i32,
        right: (rect.origin.x + rect.size.width).round() as i32,
        bottom: (rect.origin.y + rect.size.height).round() as i32,
    }
}

/// Without the menu bar and the Dock.
fn work_area_of(screen: &NSScreen) -> Option<WorkArea> {
    let rect = screen_rect(flipped(screen.visibleFrame(), first_screen_height()?));
    Some(WorkArea {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
        scale: 1.,
    })
}

pub fn work_area(handle: NativeHandle) -> Option<WorkArea> {
    work_area_of(&*own_window(handle)?.screen()?)
}

pub fn work_area_at(x: i32, y: i32) -> Option<WorkArea> {
    let height = first_screen_height()?;
    let screens = NSScreen::screens(MainThreadMarker::new()?);
    let screen = screens.iter().find(|screen| {
        let rect = screen_rect(flipped(screen.frame(), height));
        (rect.left..rect.right).contains(&x) && (rect.top..rect.bottom).contains(&y)
    })?;
    work_area_of(&screen)
}

/// GPUI already opens these windows above all others.
pub fn place(handle: NativeHandle, x: i32, y: i32, width: i32, height: i32) {
    let (Some(window), Some(screen_height)) = (own_window(handle), first_screen_height()) else {
        return;
    };
    let rect = NSRect::new(
        NSPoint::new(x.into(), y.into()),
        NSSize::new(width.into(), height.into()),
    );
    // Drawing now would call into GPUI, which is updating.
    window.setFrame_display(flipped(rect, screen_height), false);
}

/// Newer versions of macOS leave it to the app that captures whether it respects this.
pub fn exclude_from_capture(handle: NativeHandle) {
    if let Some(window) = own_window(handle) {
        window.setSharingType(NSWindowSharingType::None);
    }
}

pub fn window_minimized(handle: NativeHandle) -> bool {
    own_window(handle).is_some_and(|window| window.isMiniaturized())
}

pub fn window_rect(handle: NativeHandle) -> Option<ScreenRect> {
    let rect = own_window(handle)?.frame();
    Some(screen_rect(flipped(rect, first_screen_height()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_count_from_the_top_of_the_first_screen() {
        let rect =
            |x, y, width, height| NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
        // Under a menu bar of 34 points.
        let visible = flipped(rect(0., 0., 1470., 922.), 956.);
        assert_eq!(visible, rect(0., 34., 1470., 922.));
        // A second screen above the first one.
        let second = flipped(rect(100., 956., 1920., 1080.), 956.);
        assert_eq!(second, rect(100., -1080., 1920., 1080.));
        assert_eq!(flipped(second, 956.), rect(100., 956., 1920., 1080.));
    }
}
