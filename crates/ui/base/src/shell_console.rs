//! The app is a windowed program, so Windows gives it no console of its own.

/// Writes to the console of the shell that started this program. Output that the shell sends to
/// a file or another program still goes there.
#[cfg(windows)]
pub fn attach() {
    use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetStdHandle,
    };

    let redirected = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|stream| {
        let handle = unsafe { GetStdHandle(stream) }.ok().filter(|handle| {
            !handle.is_invalid() && unsafe { GetFileType(*handle) } != FILE_TYPE_UNKNOWN
        });
        (stream, handle)
    });
    // Points all three streams at the console, also those cmd sent elsewhere.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    for (stream, handle) in redirected {
        if let Some(handle) = handle {
            let _ = unsafe { SetStdHandle(stream, handle) };
        }
    }
}

#[cfg(not(windows))]
pub fn attach() {}
