#[cfg(windows)]
mod windows_impl;
#[cfg(windows)]
pub use windows_impl::*;

#[cfg(target_os = "linux")]
mod linux_badge;
#[cfg(target_os = "linux")]
mod linux_notifications;
#[cfg(any(windows, target_os = "macos"))]
mod tray_icon_impl;
#[cfg(any(windows, target_os = "macos"))]
pub use tray_icon_impl::Tray;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_sound;
#[cfg(target_os = "linux")]
mod linux_tray;
#[cfg(target_os = "macos")]
mod macos_audio_device;
#[cfg(not(windows))]
mod stub;
#[cfg(target_os = "linux")]
mod x11_input;
#[cfg(target_os = "linux")]
pub use linux_badge::LauncherBadge;
#[cfg(target_os = "linux")]
pub use linux_notifications::{
    BusNotification, DesktopNotifications, NotificationEvent, NotificationImage,
    notifications_inhibited,
};
#[cfg(target_os = "linux")]
pub use linux_tray::Tray;
#[cfg(not(windows))]
pub use stub::*;

pub type NativeHandle = isize;

#[cfg_attr(not(windows), allow(dead_code))]
mod stack_plan;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub scale: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShareGeometry {
    pub target: ScreenRect,
    pub work: WorkArea,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Toggle,
    Open,
    SetStatus(chatsvc::ForcedKind),
    SetStatusDuration(crate::status_choice::StatusDuration),
    ResetStatus,
    Notifications,
    Quit,
}

/// The dot on the tray icon. The order is the index into the icon sets and `TRAY_GLYPH_NAMES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayDot {
    None,
    /// Amber: the taskbar badge counts something (unread chats and activity of the shown org).
    Activity,
    /// Red: an unread mention or urgent message.
    Alert,
}

impl TrayDot {
    pub const ALL: [TrayDot; 3] = [TrayDot::None, TrayDot::Activity, TrayDot::Alert];

    pub fn color(self) -> Option<[u8; 4]> {
        match self {
            TrayDot::None => None,
            TrayDot::Activity => Some([0xf5, 0x9e, 0x0b, 0xff]),
            TrayDot::Alert => Some([0xef, 0x44, 0x44, 0xff]),
        }
    }

    /// Paints the dot in the bottom right corner, a third of the icon wide.
    pub fn paint(self, image: &mut image::RgbaImage) {
        let Some(color) = self.color() else {
            return;
        };
        let radius = image.width() as f32 * 0.32;
        let center = image.width() as f32 - radius - 0.5;
        for (column, row, pixel) in image.enumerate_pixels_mut() {
            let distance = ((column as f32 + 0.5 - center).powi(2)
                + (row as f32 + 0.5 - center).powi(2))
            .sqrt();
            if distance <= radius {
                *pixel = image::Rgba(color);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayPresence {
    pub title: String,
    pub forced: Option<chatsvc::ForcedKind>,
    pub dot: TrayDot,
}

impl TrayPresence {
    pub fn new(
        title: impl Into<String>,
        forced: Option<chatsvc::ForcedKind>,
        dot: TrayDot,
    ) -> Self {
        Self {
            title: title.into(),
            forced,
            dot,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TrayDot;

    #[test]
    fn the_dot_is_painted_in_its_colour_and_none_leaves_the_icon() {
        let base = image::RgbaImage::from_pixel(64, 64, image::Rgba([1, 2, 3, 255]));
        for dot in TrayDot::ALL {
            let mut painted = base.clone();
            dot.paint(&mut painted);
            let expected = dot.color().map_or(image::Rgba([1, 2, 3, 255]), image::Rgba);
            assert_eq!(*painted.get_pixel(52, 52), expected, "{dot:?}");
            assert_eq!(*painted.get_pixel(0, 0), image::Rgba([1, 2, 3, 255]));
        }
    }
}
