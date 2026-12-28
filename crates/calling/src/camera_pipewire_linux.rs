//! Linux PipeWire camera backend via `org.freedesktop.portal.Camera` and
//! runtime-loaded `libpipewire-0.3.so.0`.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

use crate::camera::CAPTURE_FPS;
use crate::camera_pipewire::{
    PipeWireDeviceInfo, PipeWireFrame, PipeWirePixelFormat, format_label,
};
use crate::video_quality::VideoQuality;

const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const CAMERA_INTERFACE: &str = "org.freedesktop.portal.Camera";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const PORTAL_CAMERA_NODE: &str = "portal";

const PORTAL_CALL_TIMEOUT: Duration = Duration::from_secs(5);
const PORTAL_ACCESS_TIMEOUT: Duration = Duration::from_secs(30);

fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some_and(|id| !id.is_empty())
        || std::path::Path::new("/.flatpak-info").exists()
}

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_token(prefix: &str) -> String {
    let pid = std::process::id();
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("rusty_teams_cam_{prefix}_{pid}_{seq}")
}

fn predicted_request_path(connection: &Connection, token: &str) -> Option<String> {
    let unique = connection.unique_name()?;
    let sender = unique.trim_start_matches(':').replace('.', "_");
    Some(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{token}"
    ))
}

async fn subscribe_request_response(connection: &Connection, path: &str) -> Option<MessageStream> {
    let obj_path = OwnedObjectPath::try_from(path.to_owned()).ok()?;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(REQUEST_INTERFACE)
        .ok()?
        .member("Response")
        .ok()?
        .path(obj_path)
        .ok()?
        .build();
    MessageStream::for_match_rule(rule, connection, Some(8))
        .await
        .ok()
}

async fn close_portal_request(connection: &Connection, path: &str) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        connection.call_method(
            Some(PORTAL_SERVICE),
            path,
            Some(REQUEST_INTERFACE),
            "Close",
            &(),
        ),
    )
    .await;
}

async fn wait_for_portal_response(
    stream: &mut MessageStream,
    timeout: Duration,
    stop: &AtomicBool,
) -> Option<u32> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let slice = remaining.min(Duration::from_millis(50));
        match tokio::time::timeout(slice, stream.next()).await {
            Ok(Some(Ok(msg))) => {
                let (code, _results) = msg
                    .body()
                    .deserialize::<(u32, HashMap<String, OwnedValue>)>()
                    .ok()?;
                return Some(code);
            }
            Ok(_) => return None,
            Err(_) => continue,
        }
    }
}

#[derive(Clone)]
enum PortalCameraRemote {
    Available(Arc<OwnedFd>),
    NoCamera,
    Stopped,
    PortalUnavailable,
}

async fn open_portal_camera_remote_async(stop: &AtomicBool) -> PortalCameraRemote {
    if stop.load(Ordering::SeqCst) {
        return PortalCameraRemote::Stopped;
    }
    let Ok(Ok(connection)) = tokio::time::timeout(PORTAL_CALL_TIMEOUT, Connection::session()).await
    else {
        return PortalCameraRemote::PortalUnavailable;
    };
    if stop.load(Ordering::SeqCst) {
        return PortalCameraRemote::Stopped;
    }

    let Ok(Ok(prop_reply)) = tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(PROPERTIES_INTERFACE),
            "Get",
            &(CAMERA_INTERFACE, "IsCameraPresent"),
        ),
    )
    .await
    else {
        return PortalCameraRemote::PortalUnavailable;
    };

    if let Ok(val) = prop_reply.body().deserialize::<OwnedValue>()
        && let Ok(present) = bool::try_from(val)
        && !present
    {
        return PortalCameraRemote::NoCamera;
    }
    if stop.load(Ordering::SeqCst) {
        return PortalCameraRemote::Stopped;
    }

    let token = next_token("access");
    let Some(predicted_path) = predicted_request_path(&connection, &token) else {
        return PortalCameraRemote::PortalUnavailable;
    };
    let Some(mut response_stream) = subscribe_request_response(&connection, &predicted_path).await
    else {
        return PortalCameraRemote::PortalUnavailable;
    };

    let options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
    let Ok(Ok(access_reply)) = tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(CAMERA_INTERFACE),
            "AccessCamera",
            &(options,),
        ),
    )
    .await
    else {
        return PortalCameraRemote::PortalUnavailable;
    };

    let Ok(actual_path) = access_reply.body().deserialize::<OwnedObjectPath>() else {
        return PortalCameraRemote::PortalUnavailable;
    };
    if actual_path.as_str() != predicted_path {
        let Some(rebound) = subscribe_request_response(&connection, actual_path.as_str()).await
        else {
            close_portal_request(&connection, actual_path.as_str()).await;
            return PortalCameraRemote::PortalUnavailable;
        };
        response_stream = rebound;
    }

    let Some(code) =
        wait_for_portal_response(&mut response_stream, PORTAL_ACCESS_TIMEOUT, stop).await
    else {
        close_portal_request(&connection, actual_path.as_str()).await;
        return if stop.load(Ordering::SeqCst) {
            PortalCameraRemote::Stopped
        } else {
            PortalCameraRemote::PortalUnavailable
        };
    };
    if code != 0 {
        return PortalCameraRemote::NoCamera;
    }
    if stop.load(Ordering::SeqCst) {
        return PortalCameraRemote::Stopped;
    }

    let open_options: HashMap<&str, Value<'_>> = HashMap::new();
    let Ok(Ok(remote_reply)) = tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(CAMERA_INTERFACE),
            "OpenPipeWireRemote",
            &(open_options,),
        ),
    )
    .await
    else {
        return PortalCameraRemote::PortalUnavailable;
    };

    match remote_reply.body().deserialize::<zbus::zvariant::OwnedFd>() {
        Ok(fd) => PortalCameraRemote::Available(Arc::new(OwnedFd::from(fd))),
        Err(_) => PortalCameraRemote::PortalUnavailable,
    }
}

async fn is_portal_camera_present_async() -> Option<bool> {
    let Ok(Ok(connection)) = tokio::time::timeout(PORTAL_CALL_TIMEOUT, Connection::session()).await
    else {
        return None;
    };
    let Ok(Ok(prop_reply)) = tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(PROPERTIES_INTERFACE),
            "Get",
            &(CAMERA_INTERFACE, "IsCameraPresent"),
        ),
    )
    .await
    else {
        return None;
    };
    prop_reply
        .body()
        .deserialize::<OwnedValue>()
        .ok()
        .and_then(|val| bool::try_from(val).ok())
}

fn run_portal_future<T: Clone + Send>(
    future: impl std::future::Future<Output = T> + Send,
    fallback: T,
) -> T {
    let thread_fallback = fallback.clone();
    let run = move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return thread_fallback;
        };
        runtime.block_on(future)
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        return std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("portal-camera".into())
                .spawn_scoped(scope, run)
                .ok()
                .and_then(|handle| handle.join().ok())
                .unwrap_or(fallback)
        });
    }
    run()
}

fn is_portal_camera_present() -> Option<bool> {
    run_portal_future(is_portal_camera_present_async(), None)
}

fn open_portal_camera_remote(stop: &AtomicBool) -> PortalCameraRemote {
    run_portal_future(
        open_portal_camera_remote_async(stop),
        PortalCameraRemote::PortalUnavailable,
    )
}

#[cfg(pipewire_camera_c)]
mod ffi {
    use super::*;

    #[repr(C)]
    pub struct RtPwStreamHandle {
        _private: [u8; 0],
    }

    pub type RtPwDeviceCb = unsafe extern "C" fn(
        node_id: u32,
        node_name: *const c_char,
        friendly_name: *const c_char,
        device_api: *const c_char,
        v4l2_path: *const c_char,
        user_data: *mut c_void,
    );

    pub type RtPwFrameCb = unsafe extern "C" fn(
        format_code: u32,
        width: u32,
        height: u32,
        stride: u32,
        fps: u32,
        data: *const u8,
        len: usize,
        user_data: *mut c_void,
    );

    pub type RtPwErrorCb = unsafe extern "C" fn(message: *const c_char, user_data: *mut c_void);

    unsafe extern "C" {
        pub fn rt_pw_is_available() -> i32;
        pub fn rt_pw_list_cameras(pw_fd: i32, cb: RtPwDeviceCb, user_data: *mut c_void) -> i32;
        pub fn rt_pw_stream_start(
            pw_fd: i32,
            target_object: *const c_char,
            max_width: u32,
            max_height: u32,
            sensor_width: u32,
            sensor_height: u32,
            fps: u32,
            frame_cb: RtPwFrameCb,
            error_cb: RtPwErrorCb,
            user_data: *mut c_void,
        ) -> *mut RtPwStreamHandle;
        pub fn rt_pw_stream_stop(handle: *mut RtPwStreamHandle);
    }
}

#[cfg(pipewire_camera_c)]
fn c_str_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(pipewire_camera_c)]
unsafe extern "C" fn on_device_listed(
    node_id: u32,
    node_name: *const c_char,
    friendly_name: *const c_char,
    device_api: *const c_char,
    v4l2_path: *const c_char,
    user_data: *mut c_void,
) {
    let devices = unsafe { &mut *(user_data as *mut Vec<PipeWireDeviceInfo>) };
    let node_name = c_str_opt(node_name).unwrap_or_default();
    let friendly_name = c_str_opt(friendly_name).unwrap_or_else(|| node_name.clone());
    if friendly_name.is_empty() {
        return;
    }
    devices.push(PipeWireDeviceInfo {
        node_id,
        node_name,
        friendly_name,
        device_api: c_str_opt(device_api),
        v4l2_path: c_str_opt(v4l2_path),
    });
}

#[cfg(pipewire_camera_c)]
pub(crate) fn try_list_pipewire_devices() -> Option<Vec<PipeWireDeviceInfo>> {
    if unsafe { ffi::rt_pw_is_available() } == 0 {
        return Some(Vec::new());
    }
    if in_flatpak() {
        // Never prompt for camera access while listing: only check IsCameraPresent.
        return match is_portal_camera_present() {
            Some(true) => Some(vec![PipeWireDeviceInfo {
                node_id: 0,
                node_name: PORTAL_CAMERA_NODE.to_owned(),
                friendly_name: "Camera (PipeWire)".to_owned(),
                device_api: Some("portal".to_owned()),
                v4l2_path: None,
            }]),
            Some(false) => Some(Vec::new()),
            None => None,
        };
    }
    let mut devices = Vec::<PipeWireDeviceInfo>::new();
    let rc = unsafe {
        ffi::rt_pw_list_cameras(
            -1,
            on_device_listed,
            (&mut devices as *mut Vec<PipeWireDeviceInfo>).cast(),
        )
    };
    if rc == 0 { Some(devices) } else { None }
}

#[cfg(not(pipewire_camera_c))]
pub(crate) fn try_list_pipewire_devices() -> Option<Vec<PipeWireDeviceInfo>> {
    Some(Vec::new())
}

#[cfg(pipewire_camera_c)]
struct SharedStreamState {
    latest: Mutex<(Option<(PipeWireFrame, u32)>, Option<String>)>,
    notify: Condvar,
}

#[cfg(pipewire_camera_c)]
unsafe extern "C" fn on_stream_frame(
    format_code: u32,
    width: u32,
    height: u32,
    stride: u32,
    fps: u32,
    data: *const u8,
    len: usize,
    user_data: *mut c_void,
) {
    let Some(format) = PipeWirePixelFormat::from_code(format_code) else {
        return;
    };
    if data.is_null() || len == 0 {
        return;
    }
    let state = unsafe { &*(user_data as *const SharedStreamState) };
    let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
    let frame = PipeWireFrame {
        format,
        width,
        height,
        stride,
        data: bytes,
    };
    if let Ok(mut guard) = state.latest.lock() {
        guard.0 = Some((frame, fps.max(1)));
        state.notify.notify_all();
    }
}

#[cfg(pipewire_camera_c)]
unsafe extern "C" fn on_stream_error(message: *const c_char, user_data: *mut c_void) {
    let state = unsafe { &*(user_data as *const SharedStreamState) };
    let text = c_str_opt(message).unwrap_or_else(|| "PipeWire camera stream error".to_owned());
    if let Ok(mut guard) = state.latest.lock() {
        guard.1 = Some(text);
        state.notify.notify_all();
    }
}

#[cfg(pipewire_camera_c)]
pub(crate) struct PipeWireCamera {
    handle: *mut ffi::RtPwStreamHandle,
    state: Arc<SharedStreamState>,
    label: Mutex<String>,
    _portal_fd: Option<Arc<OwnedFd>>,
}

#[cfg(pipewire_camera_c)]
unsafe impl Send for PipeWireCamera {}

#[cfg(pipewire_camera_c)]
impl PipeWireCamera {
    pub(crate) fn open(
        device: &PipeWireDeviceInfo,
        quality: VideoQuality,
        stop: &AtomicBool,
    ) -> Result<Option<Self>, String> {
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if unsafe { ffi::rt_pw_is_available() } == 0 {
            return Err("libpipewire-0.3.so.0 is not available".to_owned());
        }
        let portal_fd = if in_flatpak() {
            match open_portal_camera_remote(stop) {
                PortalCameraRemote::Available(fd) => Some(fd),
                PortalCameraRemote::Stopped => return Ok(None),
                PortalCameraRemote::NoCamera => {
                    return Err("camera access denied or no camera present in portal".to_owned());
                }
                PortalCameraRemote::PortalUnavailable => {
                    return Err("camera portal is unavailable in Flatpak".to_owned());
                }
            }
        } else {
            None
        };
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }

        let target_str = if device.node_name.trim() == PORTAL_CAMERA_NODE {
            String::new()
        } else if !device.node_name.trim().is_empty() {
            device.node_name.trim().to_owned()
        } else {
            device.node_id.to_string()
        };
        let target_cstr =
            CString::new(target_str).map_err(|_| "invalid PipeWire node name".to_owned())?;
        let (max_width, max_height) = (quality.capture_width(), quality.capture_height());
        let sensor_height = quality.largest_sensor_height();
        let state = Arc::new(SharedStreamState {
            latest: Mutex::new((None, None)),
            notify: Condvar::new(),
        });
        let raw_fd = portal_fd.as_ref().map_or(-1, |fd| fd.as_raw_fd());
        let state_ptr = Arc::as_ptr(&state) as *mut c_void;
        let handle = unsafe {
            ffi::rt_pw_stream_start(
                raw_fd,
                target_cstr.as_ptr(),
                max_width,
                max_height,
                sensor_height * 16 / 9,
                sensor_height,
                CAPTURE_FPS,
                on_stream_frame,
                on_stream_error,
                state_ptr,
            )
        };
        if handle.is_null() {
            return Err("failed to start PipeWire camera stream".to_owned());
        }

        Ok(Some(Self {
            handle,
            state,
            label: Mutex::new(format!(
                "PipeWire {}x{}@{CAPTURE_FPS}",
                max_width, max_height
            )),
            _portal_fd: portal_fd,
        }))
    }

    pub(crate) fn format_label(&self) -> String {
        self.label
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| "PipeWire".to_owned())
    }

    pub(crate) fn read_frame(
        &self,
        timeout: Duration,
        stop: &AtomicBool,
    ) -> Result<(Option<PipeWireFrame>, Duration), String> {
        let started = Instant::now();
        let deadline = started + timeout;
        let mut guard = self
            .state
            .latest
            .lock()
            .map_err(|_| "PipeWire frame lock poisoned".to_owned())?;
        loop {
            if stop.load(Ordering::SeqCst) {
                return Ok((None, started.elapsed()));
            }
            if let Some(err) = guard.1.take() {
                return Err(err);
            }
            if let Some((frame, fps)) = guard.0.take() {
                if let Ok(mut label) = self.label.lock() {
                    *label = format_label(frame.width, frame.height, fps, frame.format);
                }
                return Ok((Some(frame), started.elapsed()));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok((None, started.elapsed()));
            }
            let wait_slice = (deadline - now).min(Duration::from_millis(50));
            let (next_guard, _) = self
                .state
                .notify
                .wait_timeout(guard, wait_slice)
                .map_err(|_| "PipeWire frame condvar poisoned".to_owned())?;
            guard = next_guard;
        }
    }

    pub(crate) fn stop_stream(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                ffi::rt_pw_stream_stop(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

#[cfg(pipewire_camera_c)]
impl Drop for PipeWireCamera {
    fn drop(&mut self) {
        self.stop_stream();
    }
}

#[cfg(not(pipewire_camera_c))]
pub(crate) struct PipeWireCamera;

#[cfg(not(pipewire_camera_c))]
impl PipeWireCamera {
    pub(crate) fn open(
        _device: &PipeWireDeviceInfo,
        _quality: VideoQuality,
        _stop: &AtomicBool,
    ) -> Result<Option<Self>, String> {
        Err("built without libpipewire-0.3 development headers".to_owned())
    }

    pub(crate) fn format_label(&self) -> String {
        "PipeWire".to_owned()
    }

    pub(crate) fn read_frame(
        &self,
        _timeout: Duration,
        _stop: &AtomicBool,
    ) -> Result<(Option<PipeWireFrame>, Duration), String> {
        Err("built without libpipewire-0.3 development headers".to_owned())
    }

    pub(crate) fn stop_stream(&mut self) {}
}

#[cfg(all(test, pipewire_camera_c))]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a connected PipeWire camera"]
    fn pipewire_open_reports_negotiated_hd_format() {
        let devices = try_list_pipewire_devices().expect("PipeWire available");
        assert!(!devices.is_empty(), "expected at least one PipeWire camera");
        let stop = AtomicBool::new(false);
        for quality in [VideoQuality::Auto, VideoQuality::P1080] {
            let mut got_frame = false;
            for dev in &devices {
                match PipeWireCamera::open(dev, quality, &stop) {
                    Ok(Some(mut cam)) => {
                        let frame = cam.read_frame(Duration::from_secs(3), &stop);
                        let label = cam.format_label();
                        if matches!(frame, Ok((Some(_), _))) {
                            got_frame = true;
                        }
                        eprintln!(
                            "PipeWire {:?} ({:?}) -> {} | frame: {:?}",
                            dev.friendly_name,
                            quality,
                            label,
                            frame.map(|(f, d)| (f.map(|fr| (fr.format, fr.width, fr.height)), d))
                        );
                        cam.stop_stream();
                    }
                    Ok(None) => {
                        eprintln!("PipeWire {:?} ({:?}) -> None", dev.friendly_name, quality)
                    }
                    Err(e) => eprintln!(
                        "PipeWire {:?} ({:?}) -> Err({e})",
                        dev.friendly_name, quality
                    ),
                }
            }
            assert!(
                got_frame,
                "no PipeWire camera delivers a frame at {quality:?}"
            );
        }
    }
}
