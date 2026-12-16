//! Monitor geometry on X11. GPUI reports the whole X screen as one display, so with two
//! monitors side by side anything centered on it lands on the seam. RandR knows the monitors.

use calling::ShareKind;
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use super::{ScreenRect, ShareGeometry, WorkArea};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Monitor {
    /// The RandR monitor name atom. libwebrtc's X11 screen capturer uses it as the source id.
    pub atom: u32,
    pub rect: ScreenRect,
    pub primary: bool,
}

/// What RandR says about the X screen: its monitors and its size, all in physical pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Screen {
    pub monitors: Vec<Monitor>,
    pub width: i32,
}

fn connect() -> Option<(RustConnection, usize)> {
    std::env::var_os("DISPLAY")?;
    RustConnection::connect(None).ok()
}

fn screen_of(connection: &RustConnection, screen_number: usize) -> Option<Screen> {
    let root = connection.setup().roots.get(screen_number)?;
    let reply = connection
        .randr_get_monitors(root.root, true)
        .ok()?
        .reply()
        .ok()?;
    let monitors = reply
        .monitors
        .iter()
        .map(|monitor| Monitor {
            atom: monitor.name,
            rect: ScreenRect {
                left: i32::from(monitor.x),
                top: i32::from(monitor.y),
                right: i32::from(monitor.x) + i32::from(monitor.width),
                bottom: i32::from(monitor.y) + i32::from(monitor.height),
            },
            primary: monitor.primary,
        })
        .collect();
    Some(Screen {
        monitors,
        width: i32::from(root.width_in_pixels),
    })
}

/// The frame of X window `id` in root coordinates.
fn window_rect(connection: &RustConnection, screen_number: usize, id: u32) -> Option<ScreenRect> {
    let root = connection.setup().roots.get(screen_number)?.root;
    let geometry = connection.get_geometry(id).ok()?.reply().ok()?;
    let origin = connection
        .translate_coordinates(id, root, 0, 0)
        .ok()?
        .reply()
        .ok()?;
    let left = i32::from(origin.dst_x);
    let top = i32::from(origin.dst_y);
    Some(ScreenRect {
        left,
        top,
        right: left + i32::from(geometry.width),
        bottom: top + i32::from(geometry.height),
    })
}

fn contains(rect: ScreenRect, x: i32, y: i32) -> bool {
    (rect.left..rect.right).contains(&x) && (rect.top..rect.bottom).contains(&y)
}

fn primary_or_first(monitors: &[Monitor]) -> Option<&Monitor> {
    monitors
        .iter()
        .find(|monitor| monitor.primary)
        .or_else(|| monitors.first())
}

/// The monitor a share shows: the one the screen source names, or the one holding the centre
/// of the shared window. An unknown source falls back to the primary monitor.
pub(crate) fn shared_monitor(
    monitors: &[Monitor],
    kind: ShareKind,
    id: u64,
    window: Option<ScreenRect>,
) -> Option<Monitor> {
    let found = match kind {
        ShareKind::Screen => monitors
            .iter()
            .find(|monitor| u64::from(monitor.atom) == id),
        ShareKind::Window => window.and_then(|rect| {
            let (x, y) = (rect.left + rect.width() / 2, rect.top + rect.height() / 2);
            monitors.iter().find(|monitor| contains(monitor.rect, x, y))
        }),
    };
    found.or_else(|| primary_or_first(monitors)).copied()
}

/// Physical pixels: `scale` stays 1 because GPUI's own scale is not known here. Callers that
/// place GPUI windows convert with [`Screen::width`] against GPUI's logical display width.
pub(crate) fn share_geometry(kind: ShareKind, id: u64) -> Option<(ShareGeometry, i32)> {
    let (connection, screen_number) = connect()?;
    let screen = screen_of(&connection, screen_number)?;
    let window = match kind {
        ShareKind::Window => u32::try_from(id)
            .ok()
            .and_then(|id| window_rect(&connection, screen_number, id)),
        ShareKind::Screen => None,
    };
    let monitor = shared_monitor(&screen.monitors, kind, id, window)?;
    let target = match kind {
        ShareKind::Window => window.unwrap_or(monitor.rect),
        ShareKind::Screen => monitor.rect,
    };
    let ScreenRect {
        left,
        top,
        right,
        bottom,
    } = monitor.rect;
    Some((
        ShareGeometry {
            target,
            work: WorkArea {
                left,
                top,
                right,
                bottom,
                scale: 1.,
            },
        },
        screen.width,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> ScreenRect {
        ScreenRect {
            left,
            top,
            right,
            bottom,
        }
    }

    // Two 1920x1080 monitors side by side, the left one primary: the reported setup.
    fn two_monitors() -> Vec<Monitor> {
        vec![
            Monitor {
                atom: 412,
                rect: rect(0, 0, 1920, 1080),
                primary: true,
            },
            Monitor {
                atom: 413,
                rect: rect(1920, 0, 3840, 1080),
                primary: false,
            },
        ]
    }

    #[test]
    fn a_screen_share_finds_its_monitor_by_the_capture_source_id() {
        let monitors = two_monitors();
        let left = shared_monitor(&monitors, ShareKind::Screen, 412, None).unwrap();
        let right = shared_monitor(&monitors, ShareKind::Screen, 413, None).unwrap();
        assert_eq!(left.rect, rect(0, 0, 1920, 1080));
        assert_eq!(right.rect, rect(1920, 0, 3840, 1080));
    }

    #[test]
    fn a_window_share_uses_the_monitor_under_the_window_centre() {
        let monitors = two_monitors();
        let mostly_right = rect(1700, 100, 2700, 900);
        let found = shared_monitor(&monitors, ShareKind::Window, 99, Some(mostly_right)).unwrap();
        assert_eq!(found.atom, 413);
    }

    #[test]
    fn an_unknown_source_falls_back_to_the_primary_monitor_not_the_whole_screen() {
        let mut monitors = two_monitors();
        assert_eq!(
            shared_monitor(&monitors, ShareKind::Screen, 7, None).map(|m| m.atom),
            Some(412)
        );
        assert_eq!(
            shared_monitor(&monitors, ShareKind::Window, 7, None).map(|m| m.atom),
            Some(412)
        );
        monitors[0].primary = false;
        assert_eq!(
            shared_monitor(&monitors, ShareKind::Screen, 7, None).map(|m| m.atom),
            Some(412),
            "no primary monitor: the first one"
        );
        assert_eq!(shared_monitor(&[], ShareKind::Screen, 412, None), None);
    }
}
