//! Rounded window corners on Linux, where the app draws its own window frame.

use gpui_kit::component::window_corner_radii;
use gpui_kit::{App, Corners, Pixels, Styled, Window};

#[cfg(any(target_os = "linux", test))]
/// GTK 4 windows under libadwaita (`window.csd { border-radius: var(--window-radius) }`,
/// `--window-radius: 15px` in libadwaita 1.9).
const GNOME_WINDOW_RADIUS: f32 = 15.;
#[cfg(any(target_os = "linux", test))]
/// Other desktops round their windows less.
const OTHER_WINDOW_RADIUS: f32 = 12.;

/// The frame's corner radius on this desktop.
#[cfg(target_os = "linux")]
pub fn window_corner_radius() -> f32 {
    corner_radius_for(std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref())
}

#[cfg(any(target_os = "linux", test))]
/// `XDG_CURRENT_DESKTOP` lists the desktop's names, e.g. `ubuntu:GNOME`.
fn corner_radius_for(desktop: Option<&str>) -> f32 {
    let gnome = desktop.is_some_and(|desktop| {
        desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("GNOME"))
    });
    if gnome {
        GNOME_WINDOW_RADIUS
    } else {
        OTHER_WINDOW_RADIUS
    }
}

/// GPUI clips children square, so an element that covers the whole window (a dialog's
/// dimmed backdrop) takes the frame's rounded corners or its corners show outside them.
pub trait WindowCorners: Styled + Sized {
    fn window_corners(self, window: &Window, cx: &App) -> Self {
        self.corners(window_corner_radii(window, cx))
    }

    fn corners(self, radii: Corners<Pixels>) -> Self {
        self.rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
    }
}

impl<T: Styled> WindowCorners for T {}

#[cfg(test)]
mod tests {
    use super::corner_radius_for;

    #[test]
    fn gnome_windows_take_the_libadwaita_radius() {
        assert_eq!(corner_radius_for(Some("ubuntu:GNOME")), 15.);
        assert_eq!(corner_radius_for(Some("GNOME")), 15.);
        assert_eq!(corner_radius_for(Some("KDE")), 12.);
        assert_eq!(corner_radius_for(None), 12.);
    }
}
