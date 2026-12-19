mod about;
mod account;
mod appearance;
mod caldav_form;
mod calendar;
mod calls;
mod chats;
mod devices;
mod dialog;
mod general;
mod google_client_form;
mod help;
mod mcp;
mod nav;
mod notifications;
mod regional;
mod rows;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod sign_in_browser_form;

#[cfg(test)]
pub use dialog::metrics;
pub use dialog::{SettingsDialog, SettingsDialogEvent};
#[cfg(test)]
pub use nav::{item_selector, label, label_selector};
#[cfg(test)]
pub(crate) use rows::select_selector;
pub(crate) use rows::switch;
