use std::{cell::RefCell, sync::OnceLock};

use objc2::{AnyThread, MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSApplication, NSDockTile, NSImage};
use objc2_foundation::{NSBundle, NSData, NSSize, NSString};

use crate::notify::badge::{DOCK_ICON_PIXELS, dock_icon, icon_with_count};

/// The artwork of the bundle icon, with the margin macOS icons have.
const DOCK_ICON_PNG: &[u8] =
    include_bytes!("../../../../../app/assets/icon/teams-rust-macos-1024.png");

/// macOS does not show the label of the Dock tile for the installed app, although it accepts it
/// (#1207). There the count is drawn into the icon.
pub struct LauncherBadge {
    tile: Retained<NSDockTile>,
    /// What the Dock shows now, `None` for no count.
    shown: RefCell<Option<String>>,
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
            shown: RefCell::new(None),
            drawn,
        };
        badge.set_count(initial);
        badge
    }

    /// Does nothing when the Dock shows the same text already, as from 100 to 101.
    pub fn set_count(&self, count: usize) {
        let text = text(count);
        if *self.shown.borrow() == text {
            return;
        }
        if self.drawn {
            draw_into_icon(text.as_deref());
        } else {
            let label = text.as_deref().map(NSString::from_str);
            self.tile.setBadgeLabel(label.as_deref());
        }
        self.shown.replace(text);
    }
}

impl Drop for LauncherBadge {
    fn drop(&mut self) {
        self.set_count(0);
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
    let Some(image) = dock_image(DOCK_ICON_PNG) else {
        return;
    };
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

/// Without a count the app gets the icon of its bundle back.
fn draw_into_icon(text: Option<&str>) {
    static ICON: OnceLock<Option<image::RgbaImage>> = OnceLock::new();
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let image = text
        .zip(ICON.get_or_init(|| dock_icon(DOCK_ICON_PNG)).as_ref())
        .and_then(|(text, icon)| icon_with_count(icon, text))
        .and_then(|png| dock_image(&png));
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(image.as_deref()) };
}

/// AppKit keeps a copy of the icon at its size in points. Without a size of its own a picture of
/// 1024 pixels counts as 1024 points, and the copy takes 32 MB on a Retina display.
fn dock_image(png: &[u8]) -> Option<Retained<NSImage>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(png))?;
    let points = f64::from(DOCK_ICON_PIXELS) / 2.;
    image.setSize(NSSize::new(points, points));
    Some(image)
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

    #[test]
    fn the_same_text_is_not_set_again() {
        let tile = NSDockTile::new();
        let badge = LauncherBadge::new(tile.clone(), 100, false);
        tile.setBadgeLabel(None);
        badge.set_count(101);
        assert!(tile.badgeLabel().is_none());
        badge.set_count(99);
        assert_eq!(tile.badgeLabel().unwrap().to_string(), "99");
    }

    #[test]
    fn the_dock_picture_has_the_size_of_the_dock() {
        let image = dock_image(DOCK_ICON_PNG).unwrap();
        assert_eq!(image.size(), NSSize::new(128., 128.));
    }
}
