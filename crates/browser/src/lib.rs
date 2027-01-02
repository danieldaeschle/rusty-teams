mod bidi;
mod bidi_transport;
#[cfg(target_os = "linux")]
mod broker;
#[cfg(target_os = "linux")]
mod broker_sso;
mod browser;
mod chromium_exceptions;
mod config;
mod devtools;
mod error;
mod firefox_exceptions;
mod host;
mod http;
mod launch;
mod pipe;
mod pipe_transport;
mod process;
mod saved_sign_in;
mod saved_tabs;
mod sign_in_choice;
mod sign_in_ready;
mod targets;
mod watchdog;

pub use bidi::{Bidi, Context, remote_value_to_json};
pub use bidi_transport::{BidiTransport, session_transport};
#[cfg(target_os = "linux")]
pub use broker_sso::broker_sso;
pub use browser::{Browser, RendererState, Status, Timeouts, open_no_windows, tenant_start_url};
pub use config::{
    Config, ConfigInputs, DEBUG_PORT_ENV, DEFAULT_PORT, Engine, FIREFOX_PROFILE_NAME, PROFILE_NAME,
    Platform, flatpak_profile_folders, requested_debug_port, snap_profile_folders,
    windows_path_to_wsl,
};
pub use error::BrowserError;
pub use launch::{
    ArgumentSpec, LaunchRequest, Launcher, Owner, SystemLauncher, chrome_arguments,
    firefox_arguments, firefox_port, own_port, own_port_with_fallbacks, user_agent,
};
pub use pipe::PipeConnection;
pub use pipe_transport::PipeTransport;
pub use process::stop_browsers_holding;
pub use saved_sign_in::saved_without_keyring;
pub use session::PersonalSignIn;
pub use sign_in_choice::{
    BrowserPathError, InstalledBrowser, MAX_USER_AGENT_LEN, SignInBrowser, UserAgentError,
    automatic_browser, browser_display_name, installed_browsers, load_user_agent,
    resolve_browser_path, save_user_agent, signs_in_inside_the_app, validate_user_agent,
};
pub use targets::{APPS, App, LoginState, Mode, PERSONAL_APPS, Tab};
pub use watchdog::{BrowserEvent, Watchdog, WatchdogConfig};
