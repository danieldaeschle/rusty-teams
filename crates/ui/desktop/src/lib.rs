//! What the desktop offers: tray, badge, toasts, sounds, one running instance.

pub mod message;
pub mod notify;
pub mod single_instance;
pub mod status_choice;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub mod voice_player;
#[cfg(windows)]
pub mod windows_headset;
