//! The app is a windowed program, so Windows gives it no console of its own.

/// Writes to the console of the shell that started this program. Redirected output works without.
#[cfg(windows)]
pub fn attach() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(not(windows))]
pub fn attach() {}
