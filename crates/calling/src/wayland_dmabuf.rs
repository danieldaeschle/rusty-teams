use std::collections::HashMap;
use std::os::fd::{IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use libwebrtc::video_frame::native::NativeBuffer;
use webrtc_sys::linux_dmabuf::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    PipeWireStreamCallbacks, ffi as dmabuf_ffi,
};
use webrtc_sys::video_frame_buffer::ffi::VideoFrameBufferType;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream};

use crate::notices::{PORTAL_UNAVAILABLE_NOTICE, STOP_REASON_SYSTEM};
use crate::screen::{PortalFollowUp, SHARE_SEND_MAX_FS, ScreenFrame, ShareKind, ShareSource};

const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST_INTERFACE: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";

const SOURCE_TYPE_MONITOR: u32 = 1;
const SOURCE_TYPE_WINDOW: u32 = 2;
pub const CURSOR_MODE_EMBEDDED: u32 = 2;

const PREFLIGHT_TIMEOUT: Duration = Duration::from_millis(1500);
const PORTAL_CALL_TIMEOUT: Duration = Duration::from_secs(10);
const PORTAL_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(40);

const PROBED_RGB_FOURCCS: [u32; 4] = [
    DRM_FORMAT_XRGB8888,
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XBGR8888,
    DRM_FORMAT_ABGR8888,
];

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_token(prefix: &str) -> String {
    let pid = std::process::id();
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("rusty_teams_{prefix}_{pid}_{seq}")
}

pub(crate) fn is_dmabuf_env_truthy(value: Option<&str>) -> bool {
    matches!(value, Some(v) if !v.is_empty() && v != "0")
}

pub(crate) fn is_dmabuf_share_opted_in() -> bool {
    let enable = std::env::var("LK_ENABLE_VAAPI_DMABUF").ok();
    let disable = std::env::var("LK_DISABLE_VAAPI_DMABUF").ok();
    is_dmabuf_env_truthy(enable.as_deref()) && !is_dmabuf_env_truthy(disable.as_deref())
}

pub(crate) fn should_use_vaapi_share_encoder() -> bool {
    let on_wayland = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .is_some_and(|display| !display.is_empty());
    on_wayland
        && is_dmabuf_share_opted_in()
        && dmabuf_ffi::is_vaapi_dmabuf_encoder_active()
        && dmabuf_ffi::is_pipewire_runtime_available()
}

/// Pure pre-flight policy check for whether to prefer the Wayland DMA-BUF
/// portal + PipeWire path over WebRTC's CPU `DesktopCapturer`.
pub(crate) fn should_use_dmabuf_portal(
    wayland_display: Option<&str>,
    enable_env: Option<&str>,
    disable_env: Option<&str>,
    vaapi_dmabuf_active: bool,
    pipewire_available: bool,
    available_cursor_modes: Option<u32>,
    has_probed_modifiers: bool,
) -> bool {
    let on_wayland = wayland_display.is_some_and(|display| !display.is_empty());
    let cursor_embedded =
        available_cursor_modes.is_some_and(|modes| (modes & CURSOR_MODE_EMBEDDED) != 0);
    on_wayland
        && is_dmabuf_env_truthy(enable_env)
        && !is_dmabuf_env_truthy(disable_env)
        && vaapi_dmabuf_active
        && pipewire_available
        && cursor_embedded
        && has_probed_modifiers
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PortalStartOutcome {
    Selected(u32),
    Cancelled,
    Failed,
}

pub(crate) fn classify_portal_start(response: u32, node_id: Option<u32>) -> PortalStartOutcome {
    match response {
        0 => match node_id {
            Some(id) => PortalStartOutcome::Selected(id),
            None => PortalStartOutcome::Failed,
        },
        1 => PortalStartOutcome::Cancelled,
        _ => PortalStartOutcome::Failed,
    }
}

pub(crate) fn classify_stream_end(
    seen_frame: bool,
    session_closed: bool,
    had_error: bool,
) -> Option<&'static str> {
    if session_closed || seen_frame {
        None
    } else if had_error {
        Some(STOP_REASON_SYSTEM)
    } else {
        None
    }
}

#[cfg(test)]
pub(crate) fn select_preferred_modifier(
    probed: &[u64],
    offered: &[u64],
    blacklisted: &[u64],
) -> Option<u64> {
    probed
        .iter()
        .copied()
        .find(|mod_id| !blacklisted.contains(mod_id) && offered.contains(mod_id))
}

fn predicted_request_path(connection: &Connection, token: &str) -> Option<String> {
    let unique = connection.unique_name()?;
    let sender = unique.as_str().trim_start_matches(':').replace('.', "_");
    Some(format!(
        "/org/freedesktop/portal/desktop/request/{sender}/{token}"
    ))
}

async fn query_available_cursor_modes(connection: &Connection) -> Option<u32> {
    let reply = tokio::time::timeout(
        PREFLIGHT_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(PROPERTIES_INTERFACE),
            "Get",
            &(SCREENCAST_INTERFACE, "AvailableCursorModes"),
        ),
    )
    .await
    .ok()?
    .ok()?;
    let variant: OwnedValue = reply.body().deserialize().ok()?;
    u32::try_from(&variant).ok()
}

fn probe_all_format_modifiers() -> Vec<dmabuf_ffi::FormatModifierSet> {
    let mut sets = Vec::new();
    for fourcc in PROBED_RGB_FOURCCS {
        let modifiers = dmabuf_ffi::probe_vaapi_dmabuf_modifiers(fourcc);
        if !modifiers.is_empty() {
            sets.push(dmabuf_ffi::FormatModifierSet {
                drm_fourcc: fourcc,
                modifiers,
            });
        }
    }
    sets
}

pub(crate) struct PreflightResult {
    pub(crate) formats: Vec<dmabuf_ffi::FormatModifierSet>,
}

/// Runs the full Wayland DMA-BUF pre-flight check without opening any user
/// dialog. Returns `None` if any requirement is unmet so the caller can fall
/// back cleanly to WebRTC's built-in `DesktopCapturer`.
pub(crate) fn preflight() -> Option<PreflightResult> {
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let enable_env = std::env::var("LK_ENABLE_VAAPI_DMABUF").ok();
    let disable_env = std::env::var("LK_DISABLE_VAAPI_DMABUF").ok();
    if wayland_display.as_deref().unwrap_or("").is_empty()
        || !is_dmabuf_env_truthy(enable_env.as_deref())
        || is_dmabuf_env_truthy(disable_env.as_deref())
    {
        return None;
    }

    let vaapi_active = dmabuf_ffi::is_vaapi_dmabuf_encoder_active();
    let pipewire_available = dmabuf_ffi::is_pipewire_runtime_available();
    if !vaapi_active || !pipewire_available {
        return None;
    }

    let formats = probe_all_format_modifiers();
    if formats.is_empty() {
        log::info!(
            "Wayland DMA-BUF pre-flight: no VA-API-compatible GBM modifiers found; falling back to CPU capture"
        );
        return None;
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let cursor_modes = runtime.block_on(async {
        let connection = tokio::time::timeout(PREFLIGHT_TIMEOUT, Connection::session())
            .await
            .ok()?
            .ok()?;
        query_available_cursor_modes(&connection).await
    });

    if !should_use_dmabuf_portal(
        wayland_display.as_deref(),
        enable_env.as_deref(),
        disable_env.as_deref(),
        vaapi_active,
        pipewire_available,
        cursor_modes,
        !formats.is_empty(),
    ) {
        log::info!(
            "Wayland DMA-BUF pre-flight: portal AvailableCursorModes={cursor_modes:?} lacks Embedded (2); falling back to CPU capture"
        );
        return None;
    }

    Some(PreflightResult { formats })
}

async fn subscribe_request_response(
    connection: &Connection,
    request_path: &str,
) -> Option<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_SERVICE)
        .ok()?
        .interface(REQUEST_INTERFACE)
        .ok()?
        .member("Response")
        .ok()?
        .path(request_path)
        .ok()?
        .build();
    MessageStream::for_match_rule(rule, connection, Some(8))
        .await
        .ok()
}

async fn subscribe_session_closed(
    connection: &Connection,
    session_path: &str,
) -> Option<MessageStream> {
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL_SERVICE)
        .ok()?
        .interface(SESSION_INTERFACE)
        .ok()?
        .member("Closed")
        .ok()?
        .path(session_path)
        .ok()?
        .build();
    MessageStream::for_match_rule(rule, connection, Some(4))
        .await
        .ok()
}

async fn wait_for_portal_response(
    stream: &mut MessageStream,
    stop: &AtomicBool,
    timeout: Option<Duration>,
) -> Option<(u32, HashMap<String, OwnedValue>)> {
    let deadline = timeout.map(|d| std::time::Instant::now() + d);
    loop {
        if stop.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(limit) = deadline
            && std::time::Instant::now() >= limit
        {
            return None;
        }
        match tokio::time::timeout(POLL_INTERVAL, stream.next()).await {
            Ok(Some(Ok(message))) => {
                if let Ok(decoded) = message
                    .body()
                    .deserialize::<(u32, HashMap<String, OwnedValue>)>()
                {
                    return Some(decoded);
                }
            }
            Ok(Some(Err(_))) => return None,
            Ok(None) => return None,
            Err(_) => continue,
        }
    }
}

async fn close_portal_request(connection: &Connection, request_path: &str) {
    let _ = tokio::time::timeout(
        PORTAL_CLOSE_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            request_path,
            Some(REQUEST_INTERFACE),
            "Close",
            &(),
        ),
    )
    .await;
}

async fn close_portal_session(connection: &Connection, session_path: &str) {
    let _ = tokio::time::timeout(
        PORTAL_CLOSE_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            session_path,
            Some(SESSION_INTERFACE),
            "Close",
            &(),
        ),
    )
    .await;
}

fn extract_session_handle(results: &HashMap<String, OwnedValue>) -> Option<String> {
    let value = results.get("session_handle")?;
    if let Ok(path) = <&str>::try_from(value) {
        return Some(path.to_owned());
    }
    if let Ok(path) = OwnedObjectPath::try_from(value.clone()) {
        return Some(path.as_str().to_owned());
    }
    None
}

fn extract_first_stream_node_id(results: &HashMap<String, OwnedValue>) -> Option<u32> {
    let streams_val = results.get("streams")?;
    let streams = Vec::<(u32, HashMap<String, OwnedValue>)>::try_from(streams_val.clone()).ok()?;
    streams.first().map(|(node_id, _)| *node_id)
}

enum PortalNegotiation {
    Ready {
        connection: Connection,
        session_path: String,
        closed_stream: Option<MessageStream>,
        pw_fd: OwnedFd,
        node_id: u32,
    },
    Cancelled,
    Stopped,
    Failed,
}

fn negotiation_failure(stop: &AtomicBool) -> PortalNegotiation {
    if stop.load(Ordering::SeqCst) {
        PortalNegotiation::Stopped
    } else {
        PortalNegotiation::Failed
    }
}

async fn negotiate_portal_stream(kind: ShareKind, stop: &AtomicBool) -> PortalNegotiation {
    let Ok(connection) = Connection::session().await else {
        return negotiation_failure(stop);
    };
    negotiate_portal_stream_on(connection, kind, stop).await
}

async fn negotiate_portal_stream_on(
    connection: Connection,
    kind: ShareKind,
    stop: &AtomicBool,
) -> PortalNegotiation {
    // 1. CreateSession
    let create_token = next_token("create");
    let session_token = next_token("session");
    let Some(predicted_create) = predicted_request_path(&connection, &create_token) else {
        return negotiation_failure(stop);
    };
    let Some(mut create_stream) = subscribe_request_response(&connection, &predicted_create).await
    else {
        return negotiation_failure(stop);
    };
    let create_options = HashMap::from([
        ("handle_token", Value::from(create_token.as_str())),
        ("session_handle_token", Value::from(session_token.as_str())),
    ]);
    let create_reply = match tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(SCREENCAST_INTERFACE),
            "CreateSession",
            &(create_options,),
        ),
    )
    .await
    {
        Ok(Ok(reply)) => reply,
        _ => return negotiation_failure(stop),
    };
    let Ok(actual_create_path) = create_reply.body().deserialize::<OwnedObjectPath>() else {
        return negotiation_failure(stop);
    };
    if actual_create_path.as_str() != predicted_create {
        let Some(rebound) =
            subscribe_request_response(&connection, actual_create_path.as_str()).await
        else {
            return negotiation_failure(stop);
        };
        create_stream = rebound;
    }
    let Some((create_code, create_results)) =
        wait_for_portal_response(&mut create_stream, stop, Some(PORTAL_CALL_TIMEOUT)).await
    else {
        close_portal_request(&connection, actual_create_path.as_str()).await;
        return negotiation_failure(stop);
    };
    if create_code != 0 {
        return negotiation_failure(stop);
    }
    let Some(session_path) = extract_session_handle(&create_results) else {
        return negotiation_failure(stop);
    };
    let Ok(session_obj_path) = OwnedObjectPath::try_from(session_path.clone()) else {
        return negotiation_failure(stop);
    };

    let closed_stream = subscribe_session_closed(&connection, &session_path).await;

    // 2. SelectSources
    let select_token = next_token("select");
    let Some(predicted_select) = predicted_request_path(&connection, &select_token) else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    let Some(mut select_stream) = subscribe_request_response(&connection, &predicted_select).await
    else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    let source_type = match kind {
        ShareKind::Screen => SOURCE_TYPE_MONITOR,
        ShareKind::Window | ShareKind::Camera => SOURCE_TYPE_WINDOW,
    };
    let select_options = HashMap::from([
        ("handle_token", Value::from(select_token.as_str())),
        ("types", Value::from(source_type)),
        ("multiple", Value::from(false)),
        ("cursor_mode", Value::from(CURSOR_MODE_EMBEDDED)),
    ]);
    let select_reply = match tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(SCREENCAST_INTERFACE),
            "SelectSources",
            &(&session_obj_path, select_options),
        ),
    )
    .await
    {
        Ok(Ok(reply)) => reply,
        _ => {
            close_portal_session(&connection, &session_path).await;
            return negotiation_failure(stop);
        }
    };
    let Ok(actual_select_path) = select_reply.body().deserialize::<OwnedObjectPath>() else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    if actual_select_path.as_str() != predicted_select {
        let Some(rebound) =
            subscribe_request_response(&connection, actual_select_path.as_str()).await
        else {
            close_portal_session(&connection, &session_path).await;
            return negotiation_failure(stop);
        };
        select_stream = rebound;
    }
    let Some((select_code, _)) =
        wait_for_portal_response(&mut select_stream, stop, Some(PORTAL_CALL_TIMEOUT)).await
    else {
        close_portal_request(&connection, actual_select_path.as_str()).await;
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    if select_code != 0 {
        close_portal_session(&connection, &session_path).await;
        return if stop.load(Ordering::SeqCst) {
            PortalNegotiation::Stopped
        } else if select_code == 1 {
            PortalNegotiation::Cancelled
        } else {
            PortalNegotiation::Failed
        };
    }

    // 3. Start (user picker dialog — no hard timeout, polls `stop`).
    let start_token = next_token("start");
    let Some(predicted_start) = predicted_request_path(&connection, &start_token) else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    let Some(mut start_stream) = subscribe_request_response(&connection, &predicted_start).await
    else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    let start_options = HashMap::from([("handle_token", Value::from(start_token.as_str()))]);
    let start_reply = match tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(SCREENCAST_INTERFACE),
            "Start",
            &(&session_obj_path, "", start_options),
        ),
    )
    .await
    {
        Ok(Ok(reply)) => reply,
        _ => {
            close_portal_session(&connection, &session_path).await;
            return negotiation_failure(stop);
        }
    };
    let Ok(actual_start_path) = start_reply.body().deserialize::<OwnedObjectPath>() else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };
    if actual_start_path.as_str() != predicted_start {
        let Some(rebound) =
            subscribe_request_response(&connection, actual_start_path.as_str()).await
        else {
            close_portal_session(&connection, &session_path).await;
            return negotiation_failure(stop);
        };
        start_stream = rebound;
    }
    let Some((start_code, start_results)) =
        wait_for_portal_response(&mut start_stream, stop, None).await
    else {
        close_portal_request(&connection, actual_start_path.as_str()).await;
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };

    let node_id =
        match classify_portal_start(start_code, extract_first_stream_node_id(&start_results)) {
            PortalStartOutcome::Selected(id) => id,
            PortalStartOutcome::Cancelled => {
                close_portal_session(&connection, &session_path).await;
                return if stop.load(Ordering::SeqCst) {
                    PortalNegotiation::Stopped
                } else {
                    PortalNegotiation::Cancelled
                };
            }
            PortalStartOutcome::Failed => {
                close_portal_session(&connection, &session_path).await;
                return negotiation_failure(stop);
            }
        };

    // 4. OpenPipeWireRemote
    let empty_options: HashMap<&str, Value<'_>> = HashMap::new();
    let pw_reply = match tokio::time::timeout(
        PORTAL_CALL_TIMEOUT,
        connection.call_method(
            Some(PORTAL_SERVICE),
            PORTAL_PATH,
            Some(SCREENCAST_INTERFACE),
            "OpenPipeWireRemote",
            &(&session_obj_path, empty_options),
        ),
    )
    .await
    {
        Ok(Ok(reply)) => reply,
        _ => {
            close_portal_session(&connection, &session_path).await;
            return negotiation_failure(stop);
        }
    };
    let Ok(pw_fd) = pw_reply.body().deserialize::<zbus::zvariant::OwnedFd>() else {
        close_portal_session(&connection, &session_path).await;
        return negotiation_failure(stop);
    };

    PortalNegotiation::Ready {
        connection,
        session_path,
        closed_stream,
        pw_fd: OwnedFd::from(pw_fd),
        node_id,
    }
}

/// Runs the Wayland xdg-desktop-portal + PipeWire DMA-BUF capture lifecycle on
/// the current capture thread until `stop` is signaled or the stream ends.
pub(crate) fn run_dmabuf_portal_capture(
    kind: ShareKind,
    fps: Arc<AtomicU32>,
    preflight: PreflightResult,
    stop: &AtomicBool,
    deliver: impl FnMut(ScreenFrame) + Send + 'static,
    outcome: impl FnOnce(PortalFollowUp) + Send + 'static,
    ended: impl FnOnce(Option<String>) + Send + 'static,
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        if !stop.load(Ordering::SeqCst) {
            outcome(PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE));
        }
        return;
    };

    let (connection, session_path, mut closed_stream, pw_fd, node_id) =
        match runtime.block_on(negotiate_portal_stream(kind, stop)) {
            PortalNegotiation::Ready {
                connection,
                session_path,
                closed_stream,
                pw_fd,
                node_id,
            } => (connection, session_path, closed_stream, pw_fd, node_id),
            PortalNegotiation::Cancelled => {
                if !stop.load(Ordering::SeqCst) {
                    outcome(PortalFollowUp::Quiet);
                }
                return;
            }
            PortalNegotiation::Stopped => return,
            PortalNegotiation::Failed => {
                if !stop.load(Ordering::SeqCst) {
                    outcome(PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE));
                }
                return;
            }
        };

    if stop.load(Ordering::SeqCst) {
        runtime.block_on(close_portal_session(&connection, &session_path));
        return;
    }

    let seen_frame = Arc::new(AtomicBool::new(false));
    let seen_for_cb = seen_frame.clone();
    let deliver = Arc::new(Mutex::new(deliver));
    let deliver_for_cb = deliver.clone();
    let (end_tx, end_rx) = mpsc::channel::<(bool, String)>();

    let callbacks = Box::new(PipeWireStreamCallbacks::new(
        move |sys_buffer| {
            if sys_buffer.is_null() {
                return;
            }
            let buf_type = sys_buffer.buffer_type();
            let Some(native) = NativeBuffer::from_sys_handle(sys_buffer) else {
                return;
            };
            let screen_frame = if buf_type == VideoFrameBufferType::I420 {
                let Some(i420) = native.try_to_i420() else {
                    return;
                };
                ScreenFrame::I420(i420)
            } else {
                ScreenFrame::Native(native)
            };
            seen_for_cb.store(true, Ordering::SeqCst);
            if let Ok(mut sink) = deliver_for_cb.lock() {
                sink(screen_frame);
            }
        },
        move |had_error, detail| {
            let _ = end_tx.send((had_error, detail));
        },
    ));

    let mut last_fps = fps.load(Ordering::Relaxed).max(1);
    let raw_pw_fd = pw_fd.into_raw_fd();
    let mut stream = dmabuf_ffi::new_pipewire_dmabuf_stream(
        raw_pw_fd,
        node_id,
        last_fps,
        SHARE_SEND_MAX_FS,
        &preflight.formats,
        callbacks,
    );
    if stream.is_null() {
        runtime.block_on(close_portal_session(&connection, &session_path));
        if !stop.load(Ordering::SeqCst) {
            outcome(PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE));
        }
        return;
    }

    outcome(PortalFollowUp::Share(ShareSource {
        id: 0,
        kind,
        title: String::new(),
        camera: None,
    }));

    let mut session_closed = false;
    let mut had_error = false;

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let target_fps = fps.load(Ordering::Relaxed).max(1);
        if target_fps != last_fps {
            stream.pin_mut().set_max_fps(target_fps);
            last_fps = target_fps;
        }
        if let Ok((err, detail)) = end_rx.try_recv() {
            had_error = err;
            if err && !detail.is_empty() {
                log::warn!("PipeWire DMA-BUF stream ended with error: {detail}");
            }
            break;
        }
        if let Some(closed) = closed_stream.as_mut() {
            let received = runtime
                .block_on(async { tokio::time::timeout(POLL_INTERVAL, closed.next()).await });
            match received {
                Ok(Some(Ok(_))) => {
                    session_closed = true;
                    break;
                }
                Ok(None) | Ok(Some(Err(_))) => {
                    // Avoid busy-spinning at 100% CPU if the D-Bus signal stream closes.
                    closed_stream = None;
                    std::thread::sleep(POLL_INTERVAL);
                }
                Err(_) => {}
            }
        } else {
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    stream.pin_mut().stop();
    drop(stream);
    runtime.block_on(close_portal_session(&connection, &session_path));

    if !stop.load(Ordering::SeqCst) {
        let reason =
            classify_stream_end(seen_frame.load(Ordering::SeqCst), session_closed, had_error);
        ended(reason.map(str::to_owned));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_enforces_all_environment_and_capability_guards() {
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            None,
            None,
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("0"),
            None,
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            None,
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(should_use_dmabuf_portal(
            Some("wayland-1"),
            Some("1"),
            Some("0"),
            true,
            true,
            Some(1 | CURSOR_MODE_EMBEDDED | 4),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            None,
            Some("1"),
            None,
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some(""),
            Some("1"),
            None,
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            Some("1"),
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            None,
            false,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            None,
            true,
            false,
            Some(CURSOR_MODE_EMBEDDED),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            None,
            true,
            true,
            Some(1 | 4),
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            None,
            true,
            true,
            None,
            true,
        ));
        assert!(!should_use_dmabuf_portal(
            Some("wayland-0"),
            Some("1"),
            None,
            true,
            true,
            Some(CURSOR_MODE_EMBEDDED),
            false,
        ));
    }

    #[test]
    fn portal_start_and_stream_end_classification_matches_existing_semantics() {
        assert_eq!(
            classify_portal_start(0, Some(42)),
            PortalStartOutcome::Selected(42)
        );
        assert_eq!(classify_portal_start(0, None), PortalStartOutcome::Failed);
        assert_eq!(
            classify_portal_start(1, None),
            PortalStartOutcome::Cancelled
        );
        assert_eq!(classify_portal_start(2, None), PortalStartOutcome::Failed);

        assert_eq!(classify_stream_end(true, false, true), None);
        assert_eq!(classify_stream_end(false, true, true), None);
        assert_eq!(
            classify_stream_end(false, false, true),
            Some(STOP_REASON_SYSTEM)
        );
        assert_eq!(classify_stream_end(false, false, false), None);
    }

    #[test]
    fn modifier_selection_respects_probe_preference_and_blacklist() {
        const MOD_4_TILED: u64 = 0x0100_0000_0000_0009;
        const MOD_MTL_RC_CCS: u64 = 0x0100_0000_0000_000d;
        const MOD_LINEAR: u64 = 0;

        let probed = [MOD_4_TILED, MOD_LINEAR];
        let offered = [MOD_MTL_RC_CCS, MOD_4_TILED, MOD_LINEAR];

        assert_eq!(
            select_preferred_modifier(&probed, &offered, &[]),
            Some(MOD_4_TILED)
        );
        assert_eq!(
            select_preferred_modifier(&probed, &offered, &[MOD_4_TILED]),
            Some(MOD_LINEAR)
        );
        assert_eq!(
            select_preferred_modifier(&probed, &offered, &[MOD_4_TILED, MOD_LINEAR]),
            None
        );
        assert_eq!(
            select_preferred_modifier(&probed, &[MOD_MTL_RC_CCS], &[]),
            None
        );
    }

    #[tokio::test]
    async fn dbus_portal_wire_end_to_end_probe() {
        use std::io::{BufRead, BufReader};
        use std::os::fd::{AsFd, AsRawFd};
        use std::process::{Command, Stdio};

        let mut daemon = match Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return,
        };
        let mut addr = String::new();
        let mut reader = BufReader::new(daemon.stdout.take().unwrap());
        reader.read_line(&mut addr).unwrap();
        let addr = addr.trim().to_owned();

        // Spawn mock org.freedesktop.portal.Desktop service on the private bus.
        struct MockScreenCast {
            cursor_modes: u32,
            start_response: Arc<AtomicU32>,
            stream_node_id: u32,
        }

        #[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
        impl MockScreenCast {
            #[zbus(property)]
            fn available_cursor_modes(&self) -> u32 {
                self.cursor_modes
            }

            async fn create_session(
                &self,
                options: HashMap<String, OwnedValue>,
                #[zbus(header)] hdr: zbus::message::Header<'_>,
                #[zbus(connection)] conn: &Connection,
            ) -> zbus::fdo::Result<OwnedObjectPath> {
                let sender = hdr
                    .sender()
                    .unwrap()
                    .as_str()
                    .trim_start_matches(':')
                    .replace('.', "_");
                let token = <&str>::try_from(options.get("handle_token").unwrap()).unwrap();
                let session_token =
                    <&str>::try_from(options.get("session_handle_token").unwrap()).unwrap();
                let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
                let sess_path =
                    format!("/org/freedesktop/portal/desktop/session/{sender}/{session_token}");
                let conn_clone = conn.clone();
                let req_clone = req_path.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let mut results: HashMap<&str, Value<'_>> = HashMap::new();
                    results.insert("session_handle", Value::from(sess_path.as_str()));
                    let _ = conn_clone
                        .emit_signal(
                            Option::<&str>::None,
                            req_clone.as_str(),
                            REQUEST_INTERFACE,
                            "Response",
                            &(0u32, results),
                        )
                        .await;
                });
                Ok(OwnedObjectPath::try_from(req_path).unwrap())
            }

            async fn select_sources(
                &self,
                _session_handle: OwnedObjectPath,
                options: HashMap<String, OwnedValue>,
                #[zbus(header)] hdr: zbus::message::Header<'_>,
                #[zbus(connection)] conn: &Connection,
            ) -> zbus::fdo::Result<OwnedObjectPath> {
                // Verify portal option types match the XDG ScreenCast spec.
                assert!(u32::try_from(options.get("types").unwrap()).is_ok());
                assert!(bool::try_from(options.get("multiple").unwrap()).is_ok());
                assert_eq!(
                    u32::try_from(options.get("cursor_mode").unwrap()).unwrap(),
                    CURSOR_MODE_EMBEDDED
                );
                let sender = hdr
                    .sender()
                    .unwrap()
                    .as_str()
                    .trim_start_matches(':')
                    .replace('.', "_");
                let token = <&str>::try_from(options.get("handle_token").unwrap()).unwrap();
                let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
                let conn_clone = conn.clone();
                let req_clone = req_path.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let results: HashMap<&str, Value<'_>> = HashMap::new();
                    let _ = conn_clone
                        .emit_signal(
                            Option::<&str>::None,
                            req_clone.as_str(),
                            REQUEST_INTERFACE,
                            "Response",
                            &(0u32, results),
                        )
                        .await;
                });
                Ok(OwnedObjectPath::try_from(req_path).unwrap())
            }

            async fn start(
                &self,
                _session_handle: OwnedObjectPath,
                _parent_window: &str,
                options: HashMap<String, OwnedValue>,
                #[zbus(header)] hdr: zbus::message::Header<'_>,
                #[zbus(connection)] conn: &Connection,
            ) -> zbus::fdo::Result<OwnedObjectPath> {
                let sender = hdr
                    .sender()
                    .unwrap()
                    .as_str()
                    .trim_start_matches(':')
                    .replace('.', "_");
                let token = <&str>::try_from(options.get("handle_token").unwrap()).unwrap();
                let req_path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
                let conn_clone = conn.clone();
                let req_clone = req_path.clone();
                let start_response = self.start_response.load(Ordering::SeqCst);
                let node_id = self.stream_node_id;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let mut results: HashMap<&str, Value<'_>> = HashMap::new();
                    if start_response == 0 {
                        let props: HashMap<&str, Value<'_>> = HashMap::from([
                            ("source_type", Value::from(1u32)),
                            ("size", Value::from((1920i32, 1080i32))),
                        ]);
                        let streams: Vec<(u32, HashMap<&str, Value<'_>>)> = vec![(node_id, props)];
                        results.insert("streams", Value::from(streams));
                    }
                    let _ = conn_clone
                        .emit_signal(
                            Option::<&str>::None,
                            req_clone.as_str(),
                            REQUEST_INTERFACE,
                            "Response",
                            &(start_response, results),
                        )
                        .await;
                });
                Ok(OwnedObjectPath::try_from(req_path).unwrap())
            }

            async fn open_pipe_wire_remote(
                &self,
                _session_handle: OwnedObjectPath,
                _options: HashMap<String, OwnedValue>,
            ) -> zbus::fdo::Result<zbus::zvariant::OwnedFd> {
                let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
                Ok(zbus::zvariant::OwnedFd::from(OwnedFd::from(a)))
            }
        }

        let start_response = Arc::new(AtomicU32::new(0));
        let server = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .name(PORTAL_SERVICE)
            .unwrap()
            .serve_at(
                PORTAL_PATH,
                MockScreenCast {
                    cursor_modes: 1 | CURSOR_MODE_EMBEDDED | 4,
                    start_response: start_response.clone(),
                    stream_node_id: 77,
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();

        let client = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();

        let modes = query_available_cursor_modes(&client).await;
        assert_eq!(modes, Some(1 | CURSOR_MODE_EMBEDDED | 4));

        // 1. Full CreateSession -> SelectSources -> Start -> OpenPipeWireRemote -> Session.Closed.
        let stop = AtomicBool::new(false);
        match negotiate_portal_stream_on(client.clone(), ShareKind::Screen, &stop).await {
            PortalNegotiation::Ready {
                session_path,
                closed_stream,
                pw_fd,
                node_id,
                ..
            } => {
                assert_eq!(node_id, 77);
                assert!(pw_fd.as_fd().as_raw_fd() >= 0);
                let mut closed = closed_stream.expect("subscribed to Session.Closed");
                let empty_details: HashMap<&str, Value<'_>> = HashMap::new();
                server
                    .emit_signal(
                        Option::<&str>::None,
                        session_path.as_str(),
                        SESSION_INTERFACE,
                        "Closed",
                        &(empty_details,),
                    )
                    .await
                    .unwrap();
                let msg = tokio::time::timeout(Duration::from_secs(2), closed.next())
                    .await
                    .expect("Session.Closed signal timeout")
                    .expect("Session.Closed stream open")
                    .expect("Session.Closed message ok");
                assert_eq!(msg.header().member().map(|m| m.as_str()), Some("Closed"));
            }
            _ => panic!("expected PortalNegotiation::Ready"),
        }

        // 2. User cancel (response = 1).
        start_response.store(1, Ordering::SeqCst);
        assert!(matches!(
            negotiate_portal_stream_on(client.clone(), ShareKind::Window, &stop).await,
            PortalNegotiation::Cancelled
        ));

        // 3. Portal error (response = 2).
        start_response.store(2, Ordering::SeqCst);
        assert!(matches!(
            negotiate_portal_stream_on(client, ShareKind::Screen, &stop).await,
            PortalNegotiation::Failed
        ));

        let _ = daemon.kill();
        let _ = daemon.wait();
    }
}
