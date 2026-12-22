mod about;
mod account;
mod appearance;
mod caldav_form;
mod calendar;
mod calls;
mod chats;
mod devices;
mod dialog;
mod font_picker;
mod general;
mod google_client_form;
mod help;
mod mcp;
mod nav;
mod notifications;
mod regional;

#[cfg(any(test, feature = "test-support"))]
pub use dialog::metrics;
pub use dialog::{SettingsDialog, SettingsDialogEvent};
#[cfg(any(test, feature = "test-support"))]
pub use nav::{item_selector, label, label_selector};
