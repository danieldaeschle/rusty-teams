//! Brings another program's windows to the front.

/// Whether process `pid` is the app in front.
#[cfg(target_os = "macos")]
pub fn is_active(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier)
        .is_some_and(|app| app.isActive())
}

/// Makes process `pid` the active app, so its windows show above this one.
/// `false` when no app has that pid or macOS refused.
#[cfg(target_os = "macos")]
pub fn activate_process(pid: u32) -> bool {
    use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};

    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some_and(|app| {
        app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
    })
}
