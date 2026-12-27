//! One line for somebody who started the app from an icon and gets no window.

const TITLE: &str = "Rusty Teams";

pub fn show(text: &str) {
    eprintln!("{text}");
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
        use windows::core::HSTRING;
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(text),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
    #[cfg(target_os = "linux")]
    let command = std::process::Command::new("notify-send")
        .args(["--app-name", TITLE, "--", TITLE, text])
        .spawn();
    #[cfg(target_os = "macos")]
    let command = std::process::Command::new("osascript")
        .args(["-e", "on run argv", "-e"])
        .arg("display alert (item 1 of argv) message (item 2 of argv)")
        .args(["-e", "end run", "--", TITLE, text])
        .spawn();
    #[cfg(not(windows))]
    if let Ok(mut child) = command {
        let _ = child.wait();
    }
}
