//! A Microsoft web page inside a window of the app, signed in as the account. Windows only.

#[cfg(windows)]
mod native_windows;
#[cfg(windows)]
use native_windows as native;
#[cfg(not(windows))]
mod native_stub;
#[cfg(not(windows))]
use native_stub as native;

#[cfg(windows)]
pub use native::configure;
pub use native::{Native, available};
