use std::cell::Cell;

use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSApplication, NSDockTile};
use objc2_foundation::NSString;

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
