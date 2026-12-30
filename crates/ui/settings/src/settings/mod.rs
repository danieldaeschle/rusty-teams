mod about;
mod account;
mod accounts;
mod appearance;
mod blocked_contacts;
mod caldav_form;
mod calendar;
mod calls;
mod chats;
mod devices;
mod dialog;
mod files;
mod general;
mod google_client_form;
mod help;
mod mcp;
mod nav;
mod notifications;
mod people_list;
mod privacy;
mod regional;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod sign_in_browser_form;

#[cfg(any(test, feature = "test-support"))]
pub use dialog::metrics;
pub use dialog::{SettingsDialog, SettingsDialogEvent};
#[cfg(any(test, feature = "test-support"))]
pub use nav::{item_selector, label, label_selector};
#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    any(test, feature = "test-support")
))]
pub use sign_in_browser_form::set_thread_saved_user_agent;
