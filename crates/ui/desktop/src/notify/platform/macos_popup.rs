use gpui_kit::Window;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSScreen, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// The native window of a card.
pub struct PopupWindow(Retained<NSWindow>);

impl PopupWindow {
    pub fn of(window: &Window) -> Option<Self> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: GPUI hands out the view of an open window, and windows live on this thread.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        view.window().map(Self)
    }

    /// `x` and `y` count from the top left of the primary screen, as GPUI does. AppKit resizes
    /// the view at once and GPUI then draws it, so never call this while the app is borrowed.
    pub fn place(&self, x: i32, y: i32, width: i32, height: i32) {
        let Some(primary) =
            MainThreadMarker::new().and_then(|mtm| NSScreen::screens(mtm).firstObject())
        else {
            return;
        };
        let bottom = primary.frame().size.height - f64::from(y + height);
        let frame = NSRect::new(
            NSPoint::new(f64::from(x), bottom),
            NSSize::new(f64::from(width), f64::from(height)),
        );
        self.0.setFrame_display(frame, true);
    }
}
