//! One line for somebody who started the app from an icon and gets no window.

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
const TITLE: &str = "Rusty Teams";

/// Shows a plain-text notice and prints it to stderr. Callers must exit afterwards:
/// on macOS this initialises a plain `NSApplication`, not GPUI's subclass.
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
    {
        use std::collections::HashMap;
        use std::time::Duration;

        use zbus::Connection;
        use zbus::zvariant::Value;

        const NOTIFY_TIMEOUT: Duration = Duration::from_secs(3);
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => return log::warn!("desktop message: runtime: {error}"),
        };
        let outcome = runtime.block_on(async {
            let send = async {
                let connection = Connection::session().await?;
                connection
                    .call_method(
                        Some("org.freedesktop.Notifications"),
                        "/org/freedesktop/Notifications",
                        Some("org.freedesktop.Notifications"),
                        "Notify",
                        &(
                            TITLE,
                            0u32,
                            "",
                            TITLE,
                            text,
                            Vec::<&str>::new(),
                            HashMap::<&str, Value<'_>>::new(),
                            -1i32,
                        ),
                    )
                    .await?;
                zbus::Result::Ok(())
            };
            tokio::time::timeout(NOTIFY_TIMEOUT, send).await
        });
        // Do not wait for a blocked Unix socket connect inside zbus's blocking pool.
        runtime.shutdown_background();
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::warn!("desktop message: notifications: {error}"),
            Err(_) => log::warn!("desktop message: notifications timed out"),
        }
    }
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSAlert, NSApplication, NSApplicationActivationPolicy};
        use objc2_foundation::NSString;

        let Some(mtm) = MainThreadMarker::new() else {
            return log::warn!("desktop message: called off the main thread");
        };
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(TITLE));
        alert.setInformativeText(&NSString::from_str(text));
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        alert.runModal();
    }
}
