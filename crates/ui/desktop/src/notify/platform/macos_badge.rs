use std::cell::Cell;

use objc2::{AnyThread, MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSApplication, NSDockTile, NSImage};
use objc2_foundation::{NSBundle, NSData, NSString};

/// The artwork of the bundle icon, with the margin macOS icons have.
const DOCK_ICON_PNG: &[u8] =
    include_bytes!("../../../../../app/assets/icon/teams-rust-macos-1024.png");

/// macOS does not show the label of the Dock tile for the installed app, although it accepts it
/// (#1207). There the count is drawn into the icon.
pub struct LauncherBadge {
    tile: Retained<NSDockTile>,
    count: Cell<usize>,
    drawn: bool,
}

impl LauncherBadge {
    pub fn start(initial: usize) -> Self {
        let mtm = MainThreadMarker::new().expect("the notification center runs on the main thread");
        let tile = NSApplication::sharedApplication(mtm).dockTile();
        Self::new(tile, initial, is_bundled())
    }

    fn new(tile: Retained<NSDockTile>, initial: usize, drawn: bool) -> Self {
        let badge = Self {
            tile,
            count: Cell::new(initial),
            drawn,
        };
        badge.show(initial);
        badge
    }

    fn show(&self, count: usize) {
        if self.drawn {
            draw_into_icon(count);
        } else {
            self.tile
                .setBadgeLabel(text(count).map(|text| NSString::from_str(&text)).as_deref());
        }
    }

    pub fn set_count(&self, count: usize) {
        if self.count.replace(count) != count {
            self.show(count);
        }
    }
}

impl Drop for LauncherBadge {
    fn drop(&mut self) {
        self.show(0);
    }
}

pub fn is_bundled() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// Run outside an `.app` (`cargo run`), the Dock shows a generic executable icon:
/// show the app icon instead. A bundled app keeps the icon from its bundle.
pub fn set_unbundled_dock_icon() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if is_bundled() {
        return;
    }
    let data = NSData::with_bytes(DOCK_ICON_PNG);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

/// Without a count the app gets the icon of its bundle back.
fn draw_into_icon(count: usize) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let image = text(count)
        .and_then(|text| crate::notify::badge::icon_with_count(DOCK_ICON_PNG, &text))
        .and_then(|png| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png)));
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(image.as_deref()) };
}

fn text(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string()),
        _ => Some("99+".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_badge_tracks_the_full_count_and_clears_when_detached() {
        let tile = NSDockTile::new();
        let text = || tile.badgeLabel().map(|s| s.to_string()).unwrap_or_default();
        let badge = LauncherBadge::new(tile.clone(), 7, false);
        assert_eq!(text(), "7");
        for (count, expected) in [
            (0, ""),
            (9, "9"),
            (10, "10"),
            (99, "99"),
            (100, "99+"),
            (1, "1"),
        ] {
            badge.set_count(count);
            assert_eq!(text(), expected);
        }
        drop(badge);
        assert_eq!(text(), "");
    }
}
