/// Keeps the computer and its display awake while it lives; a call holds one from dial to hang up.
pub struct StayAwake {
    #[cfg(windows)]
    request: Option<windows::Win32::Foundation::HANDLE>,
    #[cfg(not(windows))]
    inhibitor: Option<std::process::Child>,
    #[cfg(target_os = "linux")]
    _portal: Option<portal::Inhibitor>,
}

const REASON: &str = "Teams call in progress";

/// GNOME dims and locks the screen despite a logind idle inhibitor; it follows the desktop portal.
#[cfg(target_os = "linux")]
mod portal {
    use std::collections::HashMap;

    use tokio::sync::oneshot;
    use zbus::Connection;
    use zbus::zvariant::{OwnedObjectPath, Value};

    const SERVICE: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const INTERFACE: &str = "org.freedesktop.portal.Inhibit";
    const SUSPEND: u32 = 4;
    const IDLE: u32 = 8;

    /// The portal drops the inhibitor when its bus connection closes, so a thread owns the connection.
    pub struct Inhibitor {
        _release: oneshot::Sender<()>,
    }

    pub fn acquire(reason: &str) -> Option<Inhibitor> {
        let (release, released) = oneshot::channel();
        let reason = reason.to_owned();
        std::thread::Builder::new()
            .name("portal-inhibit".into())
            .spawn(move || hold(&reason, released))
            .ok()?;
        Some(Inhibitor { _release: release })
    }

    fn hold(reason: &str, released: oneshot::Receiver<()>) {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        runtime.block_on(async {
            let mut released = released;
            // A portal that never answers must not keep this thread alive after the call.
            let inhibited = tokio::select! {
                inhibited = inhibit(reason) => inhibited,
                _ = &mut released => return,
            };
            let Some((connection, request)) = inhibited else {
                return;
            };
            let _ = released.await;
            let _ = connection
                .call_method(
                    Some(SERVICE),
                    &request,
                    Some("org.freedesktop.portal.Request"),
                    "Close",
                    &(),
                )
                .await;
        });
    }

    async fn inhibit(reason: &str) -> Option<(Connection, OwnedObjectPath)> {
        let connection = Connection::session().await.ok()?;
        let options = HashMap::from([("reason", Value::from(reason))]);
        let reply = connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(INTERFACE),
                "Inhibit",
                &("", IDLE | SUSPEND, options),
            )
            .await
            .ok()?;
        let request = reply.body().deserialize().ok()?;
        Some((connection, request))
    }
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
        // `cat` ends on EOF when this process dies, so a crash cannot leave the inhibitor behind.
        let inhibitor = std::process::Command::new("systemd-inhibit")
            .args([
                "--what=idle:sleep",
                "--who=Rusty Teams",
                &format!("--why={REASON}"),
                "--mode=block",
                "cat",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok();
        StayAwake {
            inhibitor,
            #[cfg(target_os = "linux")]
            _portal: portal::acquire(REASON),
        }
    }

    pub fn holding(&self) -> bool {
        #[cfg(windows)]
        return self.request.is_some();
        #[cfg(not(windows))]
        return self.inhibitor.is_some();
    }
}

impl Drop for StayAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(request) = self.request.take() {
            platform::release(request);
        }
        #[cfg(not(windows))]
        if let Some(mut inhibitor) = self.inhibitor.take() {
            let _ = inhibitor.kill();
            let _ = inhibitor.wait();
        }
    }
}

// SAFETY: a power request handle is a process-wide kernel object, usable and closable from any thread.
#[cfg(windows)]
unsafe impl Send for StayAwake {}
#[cfg(windows)]
unsafe impl Sync for StayAwake {}
