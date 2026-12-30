/// Keeps the computer and its display awake while it lives; a call holds one from dial to hang up.
pub struct StayAwake {
    #[cfg(windows)]
    request: Option<windows::Win32::Foundation::HANDLE>,
    #[cfg(target_os = "linux")]
    inhibitor: Option<linux::Inhibitor>,
    #[cfg(target_os = "macos")]
    activity: Option<macos::Activity>,
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
const REASON: &str = "Teams call in progress";

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::time::Duration;

    use tokio::sync::oneshot;
    use zbus::Connection;
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, Value};

    const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
    const SUSPEND: u32 = 4;
    const IDLE: u32 = 8;
    const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

    /// A thread owns the logind lock and the portal's bus connection; closing either one releases it.
    pub struct Inhibitor {
        _release: oneshot::Sender<()>,
    }

    pub fn acquire(reason: &str) -> Option<Inhibitor> {
        let (release, released) = oneshot::channel();
        let reason = reason.to_owned();
        std::thread::Builder::new()
            .name("stay-awake".into())
            .spawn(move || hold(&reason, released))
            .ok()?;
        Some(Inhibitor { _release: release })
    }

    fn hold(reason: &str, mut released: oneshot::Receiver<()>) {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => return log::warn!("stay awake: {error}"),
        };
        runtime.block_on(async {
            // GNOME dims and locks the screen despite a logind idle inhibitor; it follows the portal.
            // A Flatpak reaches only the portal, and a system without a portal only logind.
            let inhibited = async {
                tokio::join!(
                    async {
                        let lock = logind(reason).await;
                        lock.inspect_err(|error| log::debug!("stay awake: logind: {error}"))
                    },
                    async {
                        let request = portal(reason).await;
                        request.inspect_err(|error| log::debug!("stay awake: portal: {error}"))
                    },
                )
            };
            // A service that never answers must not keep this thread alive after the call.
            let (lock, request) = tokio::select! {
                inhibited = inhibited => inhibited,
                _ = &mut released => return,
            };
            if lock.is_err() && request.is_err() {
                return log::warn!("stay awake: neither logind nor the desktop portal accepted it");
            }
            let _ = released.await;
            drop(lock);
            if let Ok((connection, request)) = request {
                let close = connection.call_method(
                    Some(PORTAL_SERVICE),
                    &request,
                    Some("org.freedesktop.portal.Request"),
                    "Close",
                    &(),
                );
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, close).await;
            }
        });
    }

    /// logind inhibits until the last copy of this descriptor closes, so a crash releases it too.
    async fn logind(reason: &str) -> zbus::Result<OwnedFd> {
        let connection = Connection::system().await?;
        let reply = connection
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "Inhibit",
                &("idle:sleep", "Rusty Teams", reason, "block"),
            )
            .await?;
        let lock = reply.body().deserialize()?;
        Ok(lock)
    }

    async fn portal(reason: &str) -> zbus::Result<(Connection, OwnedObjectPath)> {
        let connection = Connection::session().await?;
        let options = HashMap::from([("reason", Value::from(reason))]);
        let reply = connection
            .call_method(
                Some(PORTAL_SERVICE),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.Inhibit"),
                "Inhibit",
                &("", IDLE | SUSPEND, options),
            )
            .await?;
        let request = reply.body().deserialize()?;
        Ok((connection, request))
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::rc::Retained;
    use objc2::runtime::{NSObjectProtocol, ProtocolObject};
    use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

    pub struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

    pub fn acquire(reason: &str) -> Activity {
        let options =
            NSActivityOptions::UserInitiated | NSActivityOptions::IdleDisplaySleepDisabled;
        Activity(
            NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(options, &NSString::from_str(reason)),
        )
    }

    impl Drop for Activity {
        fn drop(&mut self) {
            // SAFETY: the token comes from `beginActivityWithOptions_reason` and ends once.
            unsafe { NSProcessInfo::processInfo().endActivity(&self.0) };
        }
    }

    // SAFETY: the token is opaque and only handed back to `NSProcessInfo`, which is thread-safe.
    unsafe impl Send for Activity {}
    unsafe impl Sync for Activity {}
}

#[cfg(windows)]
mod platform {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Power::{
        POWER_REQUEST_TYPE, PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
        PowerRequestSystemRequired, PowerSetRequest,
    };
    use windows::Win32::System::Threading::{
        POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
    };
    use windows_core::PWSTR;

    pub const REQUESTS: [POWER_REQUEST_TYPE; 2] =
        [PowerRequestSystemRequired, PowerRequestDisplayRequired];

    pub fn acquire(reason: &str) -> Option<HANDLE> {
        let mut wide: Vec<u16> = reason.encode_utf16().chain(Some(0)).collect();
        let context = REASON_CONTEXT {
            Version: 0,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: PWSTR(wide.as_mut_ptr()),
            },
        };
        let request = unsafe { PowerCreateRequest(&context) }.ok()?;
        for kind in REQUESTS {
            let _ = unsafe { PowerSetRequest(request, kind) };
        }
        Some(request)
    }

    pub fn release(request: HANDLE) {
        for kind in REQUESTS {
            let _ = unsafe { PowerClearRequest(request, kind) };
        }
        let _ = unsafe { CloseHandle(request) };
    }
}

impl StayAwake {
    #[cfg(windows)]
    pub fn new() -> Self {
        StayAwake {
            request: platform::acquire(REASON),
        }
    }

    #[cfg(not(windows))]
    pub fn new() -> Self {
        StayAwake {
            #[cfg(target_os = "linux")]
            inhibitor: linux::acquire(REASON),
            #[cfg(target_os = "macos")]
            activity: Some(macos::acquire(REASON)),
        }
    }

    /// Whether the system was asked. On Linux the answer comes later; a refusal is only logged.
    pub fn requested(&self) -> bool {
        #[cfg(windows)]
        return self.request.is_some();
        #[cfg(target_os = "linux")]
        return self.inhibitor.is_some();
        #[cfg(target_os = "macos")]
        return self.activity.is_some();
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        return false;
    }
}

#[cfg(windows)]
impl Drop for StayAwake {
    fn drop(&mut self) {
        if let Some(request) = self.request.take() {
            platform::release(request);
        }
    }
}

// SAFETY: a power request handle is a process-wide kernel object, usable and closable from any thread.
#[cfg(windows)]
unsafe impl Send for StayAwake {}
#[cfg(windows)]
unsafe impl Sync for StayAwake {}
