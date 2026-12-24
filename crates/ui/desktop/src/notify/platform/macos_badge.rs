use std::cell::Cell;

use objc2::{AnyThread, MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSApplication, NSDockTile, NSImage};
use objc2_foundation::{NSBundle, NSData, NSString};

/// The artwork of the bundle icon, with the margin macOS icons have.
const DOCK_ICON_PNG: &[u8] =
    include_bytes!("../../../../../app/assets/icon/teams-rust-macos-1024.png");

pub struct LauncherBadge {
    tile: Retained<NSDockTile>,
    count: Cell<usize>,
}

impl LauncherBadge {
    pub fn start(initial: usize) -> Self {
        let mtm = MainThreadMarker::new().expect("the notification center runs on the main thread");
        Self::new(NSApplication::sharedApplication(mtm).dockTile(), initial)
    }

    fn new(tile: Retained<NSDockTile>, initial: usize) -> Self {
        tile.setBadgeLabel(label(initial).as_deref());
        Self {
            tile,
            count: Cell::new(initial),
        }
    }

    pub fn set_count(&self, count: usize) {
        if self.count.replace(count) != count {
            self.tile.setBadgeLabel(label(count).as_deref());
        }
    }
}

impl Drop for LauncherBadge {
    fn drop(&mut self) {
        self.tile.setBadgeLabel(None);
    }
}

pub fn is_bundled() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// Override the running Dock icon without modifying the signed app bundle.
pub fn set_dock_icon(png: &[u8]) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let default = png == app_base::app_icon::AppIcon::default().png();
    if default && is_bundled() {
        // Passing nil restores the original bundle icon.
        unsafe { app.setApplicationIconImage(None) };
        return;
    }
    let data = if default {
        NSData::with_bytes(DOCK_ICON_PNG)
    } else {
        let Ok(padded) = super::dock_art::padded_icon(png) else {
            return;
        };
        NSData::with_bytes(&padded)
    };
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    unsafe { app.setApplicationIconImage(Some(&image)) };
}

fn label(count: usize) -> Option<Retained<NSString>> {
    match count {
        0 => None,
        1..=99 => Some(NSString::from_str(&count.to_string())),
        _ => Some(NSString::from_str("99+")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_badge_tracks_the_full_count_and_clears_when_detached() {
        let tile = NSDockTile::new();
        let text = || tile.badgeLabel().map(|s| s.to_string()).unwrap_or_default();
        let badge = LauncherBadge::new(tile.clone(), 7);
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
