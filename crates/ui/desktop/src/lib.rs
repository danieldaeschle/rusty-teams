//! What the desktop offers: tray, badge, toasts, sounds, one running instance.

pub mod message;
pub mod notify;
pub mod single_instance;
pub mod status_choice;
#[cfg(windows)]
pub mod windows_headset;
