#[cfg(windows)]
mod windows_impl;
#[cfg(windows)]
pub use windows_impl::*;

#[cfg(target_os = "linux")]
mod linux_badge;
#[cfg(target_os = "linux")]
mod linux_notifications;
#[cfg(target_os = "macos")]
mod macos_notifications;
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
#[cfg(target_os = "macos")]
mod macos_badge;
#[cfg(not(windows))]
mod stub;
#[cfg(target_os = "linux")]
mod x11_input;
#[cfg(target_os = "linux")]
pub use linux_badge::LauncherBadge;
#[cfg(target_os = "linux")]
pub use linux_notifications::{DesktopNotifications, notifications_inhibited};
#[cfg(target_os = "linux")]
pub use linux_tray::Tray;
#[cfg(target_os = "macos")]
pub use macos_badge::LauncherBadge;
#[cfg(target_os = "macos")]
pub use macos_notifications::DesktopNotifications;
#[cfg(not(windows))]
pub use stub::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusNotification {
    pub logical_key: String,
    pub message_count: Option<u32>,
    pub replace_key: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub timeout_ms: i32,
    pub urgency: u8,
    pub category: String,
    pub image: Option<NotificationImage>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationEvent {
    Action {
        logical_key: String,
        action_id: String,
    },
    Reply {
        logical_key: String,
        text: String,
    },
    Closed {
        logical_key: String,
        reason: u32,
    },
}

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

/// Own presence as the tray shows it. Mirrors `app_state::PresenceKind`, which `app-base`
/// sits below and cannot name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayPresenceKind {
    Available,
    Busy,
    DoNotDisturb,
    Away,
    OutOfOffice,
    Offline,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayPresence {
    pub title: String,
    pub kind: TrayPresenceKind,
    pub forced: Option<chatsvc::ForcedKind>,
    /// Unread mentions, which only the Windows and macOS tray icons still carry. The Linux
    /// icon shows the presence instead, as Teams does, and the count stays on the badge.
    pub mention: bool,
}

impl TrayPresence {
    pub fn new(
        title: impl Into<String>,
        kind: TrayPresenceKind,
        forced: Option<chatsvc::ForcedKind>,
        mention: bool,
    ) -> Self {
        Self {
            title: title.into(),
            kind,
            forced,
            mention,
        }
    }
}
