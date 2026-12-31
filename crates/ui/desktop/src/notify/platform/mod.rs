#[cfg(windows)]
mod jump_list;
#[cfg(windows)]
mod windows_impl;
#[cfg(windows)]
pub use jump_list::{JumpList, meeting_app_id};
#[cfg(windows)]
pub use windows_impl::*;

#[cfg(target_os = "linux")]
mod linux_badge;
#[cfg(target_os = "linux")]
mod linux_notifications;
mod tray_dot;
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
#[cfg(target_os = "macos")]
mod macos_windows;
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
#[cfg(target_os = "macos")]
pub use macos_badge::{LauncherBadge, is_bundled};
#[cfg(target_os = "macos")]
pub use macos_windows::*;
/// The handle of a window that belongs to a call. On a Mac only those have one: the cards of
/// notifications are placed through GPUI there.
#[cfg(not(target_os = "macos"))]
pub use native_handle as call_window_handle;
#[cfg(not(windows))]
pub use stub::*;

pub type NativeHandle = isize;

pub const MEETING_FLAG: &str = "--meeting-shortcut";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeetingShortcut {
    pub key: u64,
    pub label: String,
}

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
    HideIcon,
    AllEvents,
    Meeting(u64),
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
}

impl TrayPresence {
    pub fn new(
        title: impl Into<String>,
        kind: TrayPresenceKind,
        forced: Option<chatsvc::ForcedKind>,
    ) -> Self {
        Self {
            title: title.into(),
            kind,
            forced,
        }
    }
}
