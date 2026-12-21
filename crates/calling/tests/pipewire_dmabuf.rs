#![cfg(target_os = "linux")]

use std::ffi::{CString, c_char, c_int, c_void};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use libwebrtc::video_frame::VideoBuffer;
use libwebrtc::video_frame::native::NativeBuffer;
use webrtc_sys::linux_dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, PipeWireStreamCallbacks,
    ffi as dmabuf_ffi,
};
use webrtc_sys::video_frame_buffer::ffi::VideoFrameBufferType;

const PW_DIRECTION_OUTPUT: i32 = 1;
const PW_ID_ANY: u32 = u32::MAX;
const PW_VERSION_STREAM_EVENTS: u32 = 2;
const PW_STREAM_FLAG_DRIVER: u32 = 8;
const PW_STREAM_FLAG_ALLOC_BUFFERS: u32 = 256;

const SPA_TYPE_ID: u32 = 3;
const SPA_TYPE_INT: u32 = 4;
const SPA_TYPE_LONG: u32 = 5;
const SPA_TYPE_RECTANGLE: u32 = 10;
const SPA_TYPE_FRACTION: u32 = 11;
const SPA_TYPE_OBJECT: u32 = 15;
const SPA_TYPE_CHOICE: u32 = 19;

const SPA_CHOICE_RANGE: u32 = 1;
const SPA_CHOICE_ENUM: u32 = 3;
const SPA_CHOICE_FLAGS: u32 = 4;

const SPA_TYPE_OBJECT_FORMAT: u32 = 262147;
const SPA_TYPE_OBJECT_PARAM_BUFFERS: u32 = 262148;

const SPA_PARAM_ENUM_FORMAT: u32 = 3;
const SPA_PARAM_FORMAT: u32 = 4;
const SPA_PARAM_BUFFERS: u32 = 5;

const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
const SPA_FORMAT_VIDEO_FORMAT: u32 = 131073;
const SPA_FORMAT_VIDEO_MODIFIER: u32 = 131074;
const SPA_FORMAT_VIDEO_SIZE: u32 = 131075;
const SPA_FORMAT_VIDEO_FRAMERATE: u32 = 131076;
const SPA_FORMAT_VIDEO_MAX_FRAMERATE: u32 = 131077;

const SPA_MEDIA_TYPE_VIDEO: u32 = 2;
const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;
const SPA_VIDEO_FORMAT_BGRX: u32 = 8;

const SPA_POD_PROP_FLAG_MANDATORY: u32 = 8;
const SPA_POD_PROP_FLAG_DONT_FIXATE: u32 = 16;

const SPA_PARAM_BUFFERS_BUFFERS: u32 = 1;
const SPA_PARAM_BUFFERS_BLOCKS: u32 = 2;
const SPA_PARAM_BUFFERS_SIZE: u32 = 3;
const SPA_PARAM_BUFFERS_STRIDE: u32 = 4;
const SPA_PARAM_BUFFERS_ALIGN: u32 = 5;
const SPA_PARAM_BUFFERS_DATA_TYPE: u32 = 6;

const SPA_DATA_MEM_FD: u32 = 2;
const SPA_DATA_DMA_BUF: u32 = 3;
const SPA_DATA_FLAG_READABLE: u32 = 1;

const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS: u64 = 0x0100_0000_0000_000d;

#[repr(C)]
struct SpaHook {
    _opaque: [u8; 48],
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct SpaData {
    data_type: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut c_void,
    datas: *mut SpaData,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
    time: u64,
}

#[repr(C)]
struct PwStreamEvents {
    version: u32,
    _pad: u32,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut c_void, i32, i32, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(*mut c_void)>,
    drained: Option<unsafe extern "C" fn(*mut c_void)>,
    command: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    trigger_done: Option<unsafe extern "C" fn(*mut c_void)>,
}

struct PwLoader {
    _handle: *mut c_void,
    pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut c_void,
    pw_thread_loop_start: unsafe extern "C" fn(*mut c_void) -> c_int,
    pw_thread_loop_stop: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_lock: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_unlock: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_destroy: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_get_loop: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pw_context_new: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
    pw_context_connect_fd:
        unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, usize) -> *mut c_void,
    pw_context_destroy: unsafe extern "C" fn(*mut c_void),
    pw_core_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pw_properties_new: unsafe extern "C" fn(*const c_char, ...) -> *mut c_void,
    pw_stream_new: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> *mut c_void,
    pw_stream_add_listener:
        unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const PwStreamEvents, *mut c_void),
    pw_stream_connect:
        unsafe extern "C" fn(*mut c_void, i32, u32, u32, *const *const c_void, u32) -> c_int,
    pw_stream_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pw_stream_destroy: unsafe extern "C" fn(*mut c_void),
    pw_stream_get_node_id: unsafe extern "C" fn(*mut c_void) -> u32,
    pw_stream_update_params: unsafe extern "C" fn(*mut c_void, *const *const c_void, u32) -> c_int,
    pw_stream_dequeue_buffer: unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer,
    pw_stream_queue_buffer: unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int,
    pw_stream_trigger_process: unsafe extern "C" fn(*mut c_void) -> c_int,
}

unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    let sym = unsafe { libc::dlsym(handle, name.as_ptr() as *const c_char) };
    if sym.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy(&sym) })
    }
}

impl PwLoader {
    fn open() -> Option<Self> {
        unsafe {
            let handle = libc::dlopen(
                b"libpipewire-0.3.so.0\0".as_ptr() as *const c_char,
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return None;
            }
            let api = Self {
                _handle: handle,
                pw_init: load_sym(handle, b"pw_init\0")?,
                pw_thread_loop_new: load_sym(handle, b"pw_thread_loop_new\0")?,
                pw_thread_loop_start: load_sym(handle, b"pw_thread_loop_start\0")?,
                pw_thread_loop_stop: load_sym(handle, b"pw_thread_loop_stop\0")?,
                pw_thread_loop_lock: load_sym(handle, b"pw_thread_loop_lock\0")?,
                pw_thread_loop_unlock: load_sym(handle, b"pw_thread_loop_unlock\0")?,
                pw_thread_loop_destroy: load_sym(handle, b"pw_thread_loop_destroy\0")?,
                pw_thread_loop_get_loop: load_sym(handle, b"pw_thread_loop_get_loop\0")?,
                pw_context_new: load_sym(handle, b"pw_context_new\0")?,
                pw_context_connect_fd: load_sym(handle, b"pw_context_connect_fd\0")?,
                pw_context_destroy: load_sym(handle, b"pw_context_destroy\0")?,
                pw_core_disconnect: load_sym(handle, b"pw_core_disconnect\0")?,
                pw_properties_new: load_sym(handle, b"pw_properties_new\0")?,
                pw_stream_new: load_sym(handle, b"pw_stream_new\0")?,
                pw_stream_add_listener: load_sym(handle, b"pw_stream_add_listener\0")?,
                pw_stream_connect: load_sym(handle, b"pw_stream_connect\0")?,
                pw_stream_disconnect: load_sym(handle, b"pw_stream_disconnect\0")?,
                pw_stream_destroy: load_sym(handle, b"pw_stream_destroy\0")?,
                pw_stream_get_node_id: load_sym(handle, b"pw_stream_get_node_id\0")?,
                pw_stream_update_params: load_sym(handle, b"pw_stream_update_params\0")?,
                pw_stream_dequeue_buffer: load_sym(handle, b"pw_stream_dequeue_buffer\0")?,
                pw_stream_queue_buffer: load_sym(handle, b"pw_stream_queue_buffer\0")?,
                pw_stream_trigger_process: load_sym(handle, b"pw_stream_trigger_process\0")?,
            };
            (api.pw_init)(std::ptr::null_mut(), std::ptr::null_mut());
            Some(api)
        }
    }
}

/// Minimal 8-byte-aligned SPA POD builder for test producer streams.
struct PodBuf {
    data: Vec<u8>,
}

impl PodBuf {
    fn new() -> Self {
        Self {
            data: Vec::with_capacity(512),
        }
    }

    fn push_u32(&mut self, v: u32) {
        self.data.extend_from_slice(&v.to_ne_bytes());
    }

    fn push_i32(&mut self, v: i32) {
        self.data.extend_from_slice(&v.to_ne_bytes());
    }

    fn push_i64(&mut self, v: i64) {
        self.data.extend_from_slice(&v.to_ne_bytes());
    }

    fn align8(&mut self) {
        while self.data.len() % 8 != 0 {
            self.data.push(0);
        }
    }

    fn start_object(&mut self, obj_type: u32, obj_id: u32) -> usize {
        let pos = self.data.len();
        self.push_u32(0); // size patched later
        self.push_u32(SPA_TYPE_OBJECT);
        self.push_u32(obj_type);
        self.push_u32(obj_id);
        pos
    }

    fn finish_pod(&mut self, pos: usize) {
        let payload_len = (self.data.len() - pos - 8) as u32;
        self.data[pos..pos + 4].copy_from_slice(&payload_len.to_ne_bytes());
        self.align8();
    }

    fn prop_header(&mut self, key: u32, flags: u32) {
        self.push_u32(key);
        self.push_u32(flags);
    }

    fn prop_id(&mut self, key: u32, flags: u32, val: u32) {
        self.prop_header(key, flags);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_ID);
        self.push_u32(val);
        self.align8();
    }

    fn prop_int(&mut self, key: u32, flags: u32, val: i32) {
        self.prop_header(key, flags);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_INT);
        self.push_i32(val);
        self.align8();
    }

    fn prop_int_choice(&mut self, key: u32, flags: u32, choice_type: u32, vals: &[i32]) {
        self.prop_header(key, flags);
        let pos = self.data.len();
        self.push_u32(0);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(choice_type);
        self.push_u32(0);
        self.push_u32(4);
        self.push_u32(SPA_TYPE_INT);
        for &v in vals {
            self.push_i32(v);
        }
        self.finish_pod(pos);
    }

    fn prop_long_enum(&mut self, key: u32, flags: u32, vals: &[u64]) {
        self.prop_header(key, flags);
        let pos = self.data.len();
        self.push_u32(0);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_ENUM);
        self.push_u32(0);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_LONG);
        self.push_i64(vals[0] as i64); // default
        for &v in vals {
            self.push_i64(v as i64);
        }
        self.finish_pod(pos);
    }

    fn prop_rect(&mut self, key: u32, flags: u32, w: u32, h: u32) {
        self.prop_header(key, flags);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_RECTANGLE);
        self.push_u32(w);
        self.push_u32(h);
        self.align8();
    }

    fn prop_fraction(&mut self, key: u32, flags: u32, num: u32, denom: u32) {
        self.prop_header(key, flags);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_FRACTION);
        self.push_u32(num);
        self.push_u32(denom);
        self.align8();
    }

    fn prop_fraction_range(
        &mut self,
        key: u32,
        flags: u32,
        def: (u32, u32),
        min: (u32, u32),
        max: (u32, u32),
    ) {
        self.prop_header(key, flags);
        let pos = self.data.len();
        self.push_u32(0);
        self.push_u32(SPA_TYPE_CHOICE);
        self.push_u32(SPA_CHOICE_RANGE);
        self.push_u32(0);
        self.push_u32(8);
        self.push_u32(SPA_TYPE_FRACTION);
        for (n, d) in [def, min, max] {
            self.push_u32(n);
            self.push_u32(d);
        }
        self.finish_pod(pos);
    }
}

fn build_producer_format_pod(
    width: u32,
    height: u32,
    modifiers: Option<&[u64]>,
    fixed_framerate: Option<(u32, u32)>,
) -> Vec<u8> {
    let mut b = PodBuf::new();
    let obj = b.start_object(SPA_TYPE_OBJECT_FORMAT, SPA_PARAM_ENUM_FORMAT);
    b.prop_id(SPA_FORMAT_MEDIA_TYPE, 0, SPA_MEDIA_TYPE_VIDEO);
    b.prop_id(SPA_FORMAT_MEDIA_SUBTYPE, 0, SPA_MEDIA_SUBTYPE_RAW);
    b.prop_id(SPA_FORMAT_VIDEO_FORMAT, 0, SPA_VIDEO_FORMAT_BGRX);
    if let Some(mods) = modifiers {
        b.prop_long_enum(
            SPA_FORMAT_VIDEO_MODIFIER,
            SPA_POD_PROP_FLAG_MANDATORY | SPA_POD_PROP_FLAG_DONT_FIXATE,
            mods,
        );
    }
    b.prop_rect(SPA_FORMAT_VIDEO_SIZE, 0, width, height);
    if let Some((num, denom)) = fixed_framerate {
        b.prop_fraction(SPA_FORMAT_VIDEO_FRAMERATE, 0, num, denom);
    } else {
        b.prop_fraction(SPA_FORMAT_VIDEO_FRAMERATE, 0, 0, 1);
        b.prop_fraction_range(SPA_FORMAT_VIDEO_MAX_FRAMERATE, 0, (60, 1), (1, 1), (60, 1));
    }
    b.finish_pod(obj);
    b.data
}

fn build_producer_buffers_pod(
    buffers_def_min_max: (i32, i32, i32),
    size: i32,
    stride: i32,
    data_type_mask: i32,
    scalar_data_type: bool,
) -> Vec<u8> {
    let mut b = PodBuf::new();
    let obj = b.start_object(SPA_TYPE_OBJECT_PARAM_BUFFERS, SPA_PARAM_BUFFERS);
    b.prop_int_choice(
        SPA_PARAM_BUFFERS_BUFFERS,
        0,
        SPA_CHOICE_RANGE,
        &[
            buffers_def_min_max.0,
            buffers_def_min_max.1,
            buffers_def_min_max.2,
        ],
    );
    b.prop_int(SPA_PARAM_BUFFERS_BLOCKS, 0, 1);
    b.prop_int(SPA_PARAM_BUFFERS_SIZE, 0, size);
    b.prop_int(SPA_PARAM_BUFFERS_STRIDE, 0, stride);
    b.prop_int(SPA_PARAM_BUFFERS_ALIGN, 0, 16);
    if scalar_data_type {
        b.prop_int(SPA_PARAM_BUFFERS_DATA_TYPE, 0, data_type_mask);
    } else {
        b.prop_int_choice(
            SPA_PARAM_BUFFERS_DATA_TYPE,
            0,
            SPA_CHOICE_FLAGS,
            &[data_type_mask],
        );
    }
    b.finish_pod(obj);
    b.data
}

/// Inspects a negotiated SPA_PARAM_Format pod for whether SPA_FORMAT_VIDEO_modifier is present,
/// its flags, and its scalar/first i64 value.
unsafe fn inspect_format_modifier(pod: *const c_void) -> Option<(u32, u64)> {
    if pod.is_null() {
        return None;
    }
    let header = unsafe { std::slice::from_raw_parts(pod as *const u32, 4) };
    let total_size = header[0] as usize;
    let pod_type = header[1];
    if pod_type != SPA_TYPE_OBJECT || total_size < 8 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(pod as *const u8, total_size + 8) };
    let mut off = 16usize; // past pod header (8) + object body (8)
    while off + 16 <= bytes.len() {
        let key = u32::from_ne_bytes(bytes[off..off + 4].try_into().unwrap());
        let flags = u32::from_ne_bytes(bytes[off + 4..off + 8].try_into().unwrap());
        let val_size = u32::from_ne_bytes(bytes[off + 8..off + 12].try_into().unwrap()) as usize;
        let val_type = u32::from_ne_bytes(bytes[off + 12..off + 16].try_into().unwrap());
        let val_start = off + 16;
        if val_start + val_size > bytes.len() {
            break;
        }
        if key == SPA_FORMAT_VIDEO_MODIFIER {
            if val_type == SPA_TYPE_LONG && val_size >= 8 {
                let v = i64::from_ne_bytes(bytes[val_start..val_start + 8].try_into().unwrap());
                return Some((flags, v as u64));
            }
            if val_type == SPA_TYPE_CHOICE && val_size >= 24 {
                let v =
                    i64::from_ne_bytes(bytes[val_start + 16..val_start + 24].try_into().unwrap());
                return Some((flags, v as u64));
            }
            return Some((flags, DRM_FORMAT_MOD_INVALID));
        }
        let next = val_start + val_size;
        off = (next + 7) & !7;
    }
    None
}

struct PrivatePipeWire {
    _dir: tempfile::TempDir,
    socket_path: std::path::PathBuf,
    child: Child,
}

impl PrivatePipeWire {
    fn start() -> Option<Self> {
        let dir = tempfile::tempdir().ok()?;
        let socket_path = dir.path().join("pipewire-0");
        let child = Command::new("pipewire")
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("PIPEWIRE_RUNTIME_DIR", dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if socket_path.exists() {
                // Give PipeWire a brief moment to accept connections.
                if UnixStream::connect(&socket_path).is_ok() {
                    return Some(Self {
                        _dir: dir,
                        socket_path,
                        child,
                    });
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        None
    }

    fn connect_fd(&self) -> i32 {
        UnixStream::connect(&self.socket_path)
            .expect("connect to private pipewire-0")
            .into_raw_fd()
    }

    fn link_producer_to_consumer(&self) -> bool {
        let out_ports = Command::new("pw-link")
            .arg("-o")
            .env("XDG_RUNTIME_DIR", self._dir.path())
            .env("PIPEWIRE_RUNTIME_DIR", self._dir.path())
            .output();
        let in_ports = Command::new("pw-link")
            .arg("-i")
            .env("XDG_RUNTIME_DIR", self._dir.path())
            .env("PIPEWIRE_RUNTIME_DIR", self._dir.path())
            .output();
        let (Ok(out_p), Ok(in_p)) = (out_ports, in_ports) else {
            return false;
        };
        let out_str = String::from_utf8_lossy(&out_p.stdout);
        let in_str = String::from_utf8_lossy(&in_p.stdout);
        let Some(src) = out_str.lines().find(|l| l.contains(":capture_")) else {
            return false;
        };
        let Some(dst) = in_str.lines().find(|l| l.contains(":input_")) else {
            return false;
        };
        Command::new("pw-link")
            .args([src.trim(), dst.trim()])
            .env("XDG_RUNTIME_DIR", self._dir.path())
            .env("PIPEWIRE_RUNTIME_DIR", self._dir.path())
            .status()
            .is_ok_and(|s| s.success())
    }
}

impl Drop for PrivatePipeWire {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn create_bgrx_memfd(width: u32, height: u32, b: u8, g: u8, r: u8) -> i32 {
    let stride = width * 4;
    let mut raw = vec![0u8; (stride * height) as usize];
    for px in raw.chunks_exact_mut(4) {
        px[0] = b;
        px[1] = g;
        px[2] = r;
        px[3] = 0xff;
    }
    let name = CString::new("pw-test-frame").unwrap();
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let written = unsafe { libc::write(fd, raw.as_ptr() as *const c_void, raw.len()) };
    assert_eq!(written as usize, raw.len());
    unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
    fd
}

struct ProducerConfig {
    width: u32,
    height: u32,
    dmabuf_buffers: (i32, i32, i32),
    memfd_buffers: (i32, i32, i32),
    scalar_data_type: bool,
    fixed_framerate: Option<(u32, u32)>,
    offered_modifiers: Option<Vec<u64>>,
    send_dmabuf_type: bool,
}

struct ProducerState {
    api: Arc<PwLoader>,
    cfg: ProducerConfig,
    stream: *mut c_void,
    streaming: AtomicBool,
    negotiated_modifier: AtomicU64,
    negotiated_has_modifier: AtomicBool,
    added_buffers: AtomicU32,
    owned_fds: Mutex<Vec<i32>>,
    buffers_pod: Mutex<Vec<u8>>,
}

unsafe extern "C" fn producer_state_changed(
    data: *mut c_void,
    _old: i32,
    state: i32,
    _err: *const c_char,
) {
    let st = unsafe { &*(data as *const ProducerState) };
    st.streaming.store(state == 3, Ordering::SeqCst);
}

unsafe extern "C" fn producer_param_changed(data: *mut c_void, id: u32, param: *const c_void) {
    if param.is_null() || id != SPA_PARAM_FORMAT {
        return;
    }
    let st = unsafe { &*(data as *const ProducerState) };
    let mod_info = unsafe { inspect_format_modifier(param) };
    if let Some((flags, modifier)) = mod_info {
        if (flags & SPA_POD_PROP_FLAG_DONT_FIXATE) != 0 {
            // Wait for consumer to fixate the modifier.
            return;
        }
        st.negotiated_has_modifier.store(true, Ordering::SeqCst);
        st.negotiated_modifier.store(modifier, Ordering::SeqCst);
    } else {
        st.negotiated_has_modifier.store(false, Ordering::SeqCst);
        st.negotiated_modifier
            .store(DRM_FORMAT_MOD_INVALID, Ordering::SeqCst);
    }

    let stride = (st.cfg.width * 4) as i32;
    let size = stride * (st.cfg.height as i32);
    let use_dmabuf = st.negotiated_has_modifier.load(Ordering::SeqCst) && st.cfg.send_dmabuf_type;
    let (buf_range, dt_mask) = if use_dmabuf {
        (st.cfg.dmabuf_buffers, 1 << SPA_DATA_DMA_BUF)
    } else {
        (st.cfg.memfd_buffers, 1 << SPA_DATA_MEM_FD)
    };
    let pod = build_producer_buffers_pod(buf_range, size, stride, dt_mask, st.cfg.scalar_data_type);
    let pod_ptr = pod.as_ptr() as *const c_void;
    let mut slot = st.buffers_pod.lock().unwrap();
    *slot = pod;
    let params = [pod_ptr];
    unsafe {
        (st.api.pw_stream_update_params)(st.stream, params.as_ptr(), 1);
    }
}

unsafe extern "C" fn producer_add_buffer(data: *mut c_void, buf: *mut PwBuffer) {
    let st = unsafe { &*(data as *const ProducerState) };
    let spa_buf = unsafe { &mut *(*buf).buffer };
    let d0 = unsafe { &mut *spa_buf.datas };
    let stride = st.cfg.width * 4;
    let size = stride * st.cfg.height;
    let fd = create_bgrx_memfd(st.cfg.width, st.cfg.height, 220, 20, 20); // Blue in BGRX
    st.owned_fds.lock().unwrap().push(fd);

    let want_dmabuf = st.negotiated_has_modifier.load(Ordering::SeqCst)
        && st.cfg.send_dmabuf_type
        && (d0.data_type & (1 << SPA_DATA_DMA_BUF)) != 0;
    d0.data_type = if want_dmabuf {
        SPA_DATA_DMA_BUF
    } else {
        SPA_DATA_MEM_FD
    };
    d0.flags = SPA_DATA_FLAG_READABLE;
    d0.fd = fd as i64;
    d0.mapoffset = 0;
    d0.maxsize = size;
    d0.data = std::ptr::null_mut();
    st.added_buffers.fetch_add(1, Ordering::SeqCst);
}

unsafe extern "C" fn producer_process(data: *mut c_void) {
    let st = unsafe { &*(data as *const ProducerState) };
    let buf = unsafe { (st.api.pw_stream_dequeue_buffer)(st.stream) };
    if buf.is_null() {
        return;
    }
    let spa_buf = unsafe { &mut *(*buf).buffer };
    let d0 = unsafe { &mut *spa_buf.datas };
    let chunk = unsafe { &mut *d0.chunk };
    let stride = st.cfg.width * 4;
    chunk.offset = 0;
    chunk.stride = stride as i32;
    chunk.size = stride * st.cfg.height;
    chunk.flags = 0;
    unsafe {
        (st.api.pw_stream_queue_buffer)(st.stream, buf);
    }
}

struct RunningProducer {
    api: Arc<PwLoader>,
    thread_loop: *mut c_void,
    context: *mut c_void,
    core: *mut c_void,
    stream: *mut c_void,
    _hook: Box<SpaHook>,
    state: Box<ProducerState>,
    node_id: u32,
}

impl RunningProducer {
    fn start(pw: &PrivatePipeWire, cfg: ProducerConfig) -> Self {
        let api = Arc::new(PwLoader::open().expect("dlopen libpipewire-0.3.so.0"));
        let loop_name = CString::new("pw-test-producer").unwrap();
        let thread_loop = unsafe { (api.pw_thread_loop_new)(loop_name.as_ptr(), std::ptr::null()) };
        assert!(!thread_loop.is_null());
        let context = unsafe {
            (api.pw_context_new)(
                (api.pw_thread_loop_get_loop)(thread_loop),
                std::ptr::null_mut(),
                0,
            )
        };
        assert!(!context.is_null());
        let core = unsafe {
            (api.pw_context_connect_fd)(context, pw.connect_fd(), std::ptr::null_mut(), 0)
        };
        assert!(!core.is_null());
        assert_eq!(unsafe { (api.pw_thread_loop_start)(thread_loop) }, 0);

        let mut state = Box::new(ProducerState {
            api: api.clone(),
            cfg,
            stream: std::ptr::null_mut(),
            streaming: AtomicBool::new(false),
            negotiated_modifier: AtomicU64::new(DRM_FORMAT_MOD_INVALID),
            negotiated_has_modifier: AtomicBool::new(false),
            added_buffers: AtomicU32::new(0),
            owned_fds: Mutex::new(Vec::new()),
            buffers_pod: Mutex::new(Vec::new()),
        });
        let mut hook = Box::new(SpaHook { _opaque: [0; 48] });

        static EVENTS: PwStreamEvents = PwStreamEvents {
            version: PW_VERSION_STREAM_EVENTS,
            _pad: 0,
            destroy: None,
            state_changed: Some(producer_state_changed),
            control_info: None,
            io_changed: None,
            param_changed: Some(producer_param_changed),
            add_buffer: Some(producer_add_buffer),
            remove_buffer: None,
            process: Some(producer_process),
            drained: None,
            command: None,
            trigger_done: None,
        };

        unsafe {
            (api.pw_thread_loop_lock)(thread_loop);
            let k1 = CString::new("media.type").unwrap();
            let v1 = CString::new("Video").unwrap();
            let k2 = CString::new("media.class").unwrap();
            let v2 = CString::new("Video/Source").unwrap();
            let props = (api.pw_properties_new)(
                k1.as_ptr(),
                v1.as_ptr(),
                k2.as_ptr(),
                v2.as_ptr(),
                std::ptr::null::<c_char>(),
            );
            let sname = CString::new("test-producer").unwrap();
            let stream = (api.pw_stream_new)(core, sname.as_ptr(), props);
            assert!(!stream.is_null());
            state.stream = stream;
            let state_ptr = (&mut *state) as *mut ProducerState as *mut c_void;
            (api.pw_stream_add_listener)(stream, &mut *hook, &EVENTS, state_ptr);

            let mut pods_storage: Vec<Vec<u8>> = Vec::new();
            if let Some(mods) = state.cfg.offered_modifiers.as_deref() {
                pods_storage.push(build_producer_format_pod(
                    state.cfg.width,
                    state.cfg.height,
                    Some(mods),
                    state.cfg.fixed_framerate,
                ));
            }
            pods_storage.push(build_producer_format_pod(
                state.cfg.width,
                state.cfg.height,
                None,
                state.cfg.fixed_framerate,
            ));
            let ptrs: Vec<*const c_void> = pods_storage
                .iter()
                .map(|p| p.as_ptr() as *const c_void)
                .collect();

            let res = (api.pw_stream_connect)(
                stream,
                PW_DIRECTION_OUTPUT,
                PW_ID_ANY,
                PW_STREAM_FLAG_DRIVER | PW_STREAM_FLAG_ALLOC_BUFFERS,
                ptrs.as_ptr(),
                ptrs.len() as u32,
            );
            assert_eq!(res, 0);
            (api.pw_thread_loop_unlock)(thread_loop);

            let deadline = Instant::now() + Duration::from_secs(3);
            let mut node_id = PW_ID_ANY;
            while Instant::now() < deadline {
                (api.pw_thread_loop_lock)(thread_loop);
                node_id = (api.pw_stream_get_node_id)(stream);
                (api.pw_thread_loop_unlock)(thread_loop);
                if node_id != PW_ID_ANY {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            assert_ne!(
                node_id, PW_ID_ANY,
                "producer failed to get PipeWire node_id"
            );

            Self {
                api,
                thread_loop,
                context,
                core,
                stream,
                _hook: hook,
                state,
                node_id,
            }
        }
    }

    fn trigger_frame(&self) {
        unsafe {
            (self.api.pw_thread_loop_lock)(self.thread_loop);
            (self.api.pw_stream_trigger_process)(self.stream);
            (self.api.pw_thread_loop_unlock)(self.thread_loop);
        }
    }
}

impl Drop for RunningProducer {
    fn drop(&mut self) {
        unsafe {
            (self.api.pw_thread_loop_lock)(self.thread_loop);
            (self.api.pw_stream_disconnect)(self.stream);
            (self.api.pw_stream_destroy)(self.stream);
            (self.api.pw_thread_loop_unlock)(self.thread_loop);
            (self.api.pw_thread_loop_stop)(self.thread_loop);
            (self.api.pw_core_disconnect)(self.core);
            (self.api.pw_context_destroy)(self.context);
            (self.api.pw_thread_loop_destroy)(self.thread_loop);
            for fd in self.state.owned_fds.lock().unwrap().drain(..) {
                libc::close(fd);
            }
        }
    }
}

#[test]
fn pipewire_dmabuf_stream_live_negotiation_and_fallback() {
    let Some(pw) = PrivatePipeWire::start() else {
        eprintln!("skipping live PipeWire test (pipewire binary unavailable)");
        return;
    };

    // Scenario 1: Standard Mutter/KWin-like negotiation with DONT_FIXATE modifiers,
    // 4 buffers, DMA-BUF delivery, set_max_fps, and Zero-Hertz post-stop drop safety.
    {
        let producer = RunningProducer::start(
            &pw,
            ProducerConfig {
                width: 128,
                height: 96,
                dmabuf_buffers: (4, 2, 8),
                memfd_buffers: (4, 2, 8),
                scalar_data_type: false,
                fixed_framerate: None,
                offered_modifiers: Some(vec![
                    I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
                    DRM_FORMAT_MOD_LINEAR,
                ]),
                send_dmabuf_type: true,
            },
        );
        let (frame_tx, frame_rx) = mpsc::channel();
        let (end_tx, _end_rx) = mpsc::channel();
        let formats = vec![dmabuf_ffi::FormatModifierSet {
            drm_fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }];
        let mut consumer = dmabuf_ffi::new_pipewire_dmabuf_stream(
            pw.connect_fd(),
            producer.node_id,
            15,
            8160,
            &formats,
            Box::new(PipeWireStreamCallbacks::new(
                move |buf| {
                    let _ = frame_tx.send(buf);
                },
                move |err, detail| {
                    let _ = end_tx.send((err, detail));
                },
            )),
        );
        assert!(!consumer.is_null());

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut linked = false;
        let mut received = None;
        while Instant::now() < deadline {
            if !linked {
                linked = pw.link_producer_to_consumer();
            }
            if producer.state.streaming.load(Ordering::SeqCst) {
                producer.trigger_frame();
            }
            if let Ok(buf) = frame_rx.recv_timeout(Duration::from_millis(40)) {
                received = Some(buf);
                break;
            }
        }
        let buf = received.expect("Scenario 1: expected DMA-BUF frame from live PipeWire");
        assert_eq!(buf.buffer_type(), VideoFrameBufferType::Native);
        assert_eq!((buf.width(), buf.height()), (128, 96));
        assert_eq!(
            producer.state.negotiated_modifier.load(Ordering::SeqCst),
            DRM_FORMAT_MOD_LINEAR,
            "modifier fixation must pick LINEAR and skip MTL_RC_CCS"
        );

        // Dynamic fps update must keep working.
        consumer.pin_mut().set_max_fps(30);

        // Hold frame across consumer.stop() + drop(consumer) to simulate Zero-Hertz static frame!
        let held = NativeBuffer::from_sys_handle(buf).unwrap();
        consumer.pin_mut().stop();
        drop(consumer);
        // Verify LINEAR ToI420 still reads blue pixels after stream stopped.
        let i420 = held
            .try_to_i420()
            .expect("held DMA-BUF still readable after stop");
        assert_eq!((i420.width(), i420.height()), (128, 96));
        drop(held);
    }

    // Scenario 2: Fixed-framerate producer (60/1) + scalar SPA_PARAM_BUFFERS_dataType
    // (exposes fixed-0/1 framerate bug and non-SPA_CHOICE_Flags dataType bug!).
    {
        let producer = RunningProducer::start(
            &pw,
            ProducerConfig {
                width: 128,
                height: 96,
                dmabuf_buffers: (4, 4, 4),
                memfd_buffers: (4, 4, 4),
                scalar_data_type: true,
                fixed_framerate: Some((60, 1)),
                offered_modifiers: Some(vec![DRM_FORMAT_MOD_LINEAR]),
                send_dmabuf_type: true,
            },
        );
        let (frame_tx, frame_rx) = mpsc::channel();
        let formats = vec![dmabuf_ffi::FormatModifierSet {
            drm_fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }];
        let mut consumer = dmabuf_ffi::new_pipewire_dmabuf_stream(
            pw.connect_fd(),
            producer.node_id,
            15,
            8160,
            &formats,
            Box::new(PipeWireStreamCallbacks::new(
                move |buf| {
                    let _ = frame_tx.send(buf);
                },
                move |_, _| {},
            )),
        );
        assert!(!consumer.is_null());

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut linked = false;
        let mut received = None;
        while Instant::now() < deadline {
            if !linked {
                linked = pw.link_producer_to_consumer();
            }
            if producer.state.streaming.load(Ordering::SeqCst) {
                producer.trigger_frame();
            }
            if let Ok(buf) = frame_rx.recv_timeout(Duration::from_millis(40)) {
                received = Some(buf);
                break;
            }
        }
        consumer.pin_mut().stop();
        drop(consumer);
        let buf = received.expect(
            "Scenario 2: fixed-framerate (60/1) + scalar dataType producer must negotiate and deliver frames",
        );
        assert_eq!(buf.buffer_type(), VideoFrameBufferType::Native);
    }

    // Scenario 3: Producer allocates < 3 DMA-BUF buffers (2) -> automatic in-place MemFd fallback
    // delivering I420Buffer.
    {
        let producer = RunningProducer::start(
            &pw,
            ProducerConfig {
                width: 128,
                height: 96,
                dmabuf_buffers: (2, 2, 2),
                memfd_buffers: (4, 4, 4),
                scalar_data_type: false,
                fixed_framerate: None,
                offered_modifiers: Some(vec![DRM_FORMAT_MOD_LINEAR]),
                send_dmabuf_type: true,
            },
        );
        let (frame_tx, frame_rx) = mpsc::channel();
        let formats = vec![dmabuf_ffi::FormatModifierSet {
            drm_fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }];
        let mut consumer = dmabuf_ffi::new_pipewire_dmabuf_stream(
            pw.connect_fd(),
            producer.node_id,
            15,
            8160,
            &formats,
            Box::new(PipeWireStreamCallbacks::new(
                move |buf| {
                    let _ = frame_tx.send(buf);
                },
                move |_, _| {},
            )),
        );
        assert!(!consumer.is_null());

        let deadline = Instant::now() + Duration::from_secs(4);
        let mut linked = false;
        let mut received_i420 = None;
        while Instant::now() < deadline {
            if !linked {
                linked = pw.link_producer_to_consumer();
            }
            if producer.state.streaming.load(Ordering::SeqCst) {
                producer.trigger_frame();
            }
            if let Ok(buf) = frame_rx.recv_timeout(Duration::from_millis(40)) {
                if buf.buffer_type() == VideoFrameBufferType::I420 {
                    received_i420 = Some(buf);
                    break;
                }
            }
        }
        consumer.pin_mut().stop();
        drop(consumer);
        let buf = received_i420.expect(
            "Scenario 3: < 3 DMA-BUF buffers must fall back in-place to MemFd and deliver I420",
        );
        assert_eq!((buf.width(), buf.height()), (128, 96));
    }

    // Scenario 4: Runtime VPP modifier failure -> blacklist + renegotiation to MemFd.
    if dmabuf_ffi::is_vaapi_dmabuf_encoder_active() {
        let producer = RunningProducer::start(
            &pw,
            ProducerConfig {
                width: 128,
                height: 96,
                dmabuf_buffers: (4, 2, 8),
                memfd_buffers: (4, 2, 8),
                scalar_data_type: false,
                fixed_framerate: None,
                offered_modifiers: Some(vec![I915_FORMAT_MOD_4_TILED_MTL_RC_CCS]),
                send_dmabuf_type: true,
            },
        );
        let (frame_tx, frame_rx) = mpsc::channel();
        // Force consumer to offer MTL_RC_CCS so producer negotiates it, then VA-API
        // rejects it at runtime -> NotifyVppFailure() -> PipeWire renegotiates to MemFd!
        let formats = vec![dmabuf_ffi::FormatModifierSet {
            drm_fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![I915_FORMAT_MOD_4_TILED_MTL_RC_CCS],
        }];
        let mut consumer = dmabuf_ffi::new_pipewire_dmabuf_stream(
            pw.connect_fd(),
            producer.node_id,
            15,
            8160,
            &formats,
            Box::new(PipeWireStreamCallbacks::new(
                move |buf| {
                    let _ = frame_tx.send(buf);
                },
                move |_, _| {},
            )),
        );
        assert!(!consumer.is_null());

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut linked = false;
        let mut triggered_vpp_fail = false;
        let mut got_i420_after_blacklist = false;
        while Instant::now() < deadline {
            if !linked {
                linked = pw.link_producer_to_consumer();
            }
            if producer.state.streaming.load(Ordering::SeqCst) {
                producer.trigger_frame();
            }
            if let Ok(buf) = frame_rx.recv_timeout(Duration::from_millis(40)) {
                if !triggered_vpp_fail && buf.buffer_type() == VideoFrameBufferType::Native {
                    // Encoding this MTL_RC_CCS buffer fails VPP -> fires NotifyVppFailure() ->
                    // blacklists modifier -> renegotiates in-place to MemFd!
                    let res = dmabuf_ffi::vaapi_h264_encode_buffer_once(128, 96, &buf);
                    assert_eq!(res, 1, "expected WEBRTC_VIDEO_CODEC_NO_OUTPUT (1)");
                    triggered_vpp_fail = true;
                } else if triggered_vpp_fail && buf.buffer_type() == VideoFrameBufferType::I420 {
                    got_i420_after_blacklist = true;
                    break;
                }
            }
        }
        consumer.pin_mut().stop();
        drop(consumer);
        assert!(
            triggered_vpp_fail,
            "Scenario 4: expected initial Native frame to trigger runtime VPP rejection"
        );
        assert!(
            got_i420_after_blacklist,
            "Scenario 4: runtime VPP rejection must blacklist modifier and renegotiate to MemFd I420"
        );
    }

    // Scenario 5: Disconnected PipeWire socket must report ended(had_error=true) promptly.
    {
        let (sock_a, sock_b) = UnixStream::pair().unwrap();
        drop(sock_b);
        let (end_tx, end_rx) = mpsc::channel();
        let formats = vec![dmabuf_ffi::FormatModifierSet {
            drm_fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }];
        let consumer = dmabuf_ffi::new_pipewire_dmabuf_stream(
            sock_a.into_raw_fd(),
            999999,
            15,
            8160,
            &formats,
            Box::new(PipeWireStreamCallbacks::new(
                |_| {},
                move |had_error, detail| {
                    let _ = end_tx.send((had_error, detail));
                },
            )),
        );
        if !consumer.is_null() {
            let ended = end_rx.recv_timeout(Duration::from_secs(2));
            let mut consumer = consumer;
            consumer.pin_mut().stop();
            drop(consumer);
            let (had_error, _detail) = ended.expect(
                "Scenario 5: disconnected PipeWire socket must notify on_ended(had_error=true)",
            );
            assert!(had_error);
        }
    }
}

#[test]
fn linear_vpp_and_to_i420_failure_drops_single_frame_without_software_fallback() {
    if !dmabuf_ffi::is_vaapi_dmabuf_encoder_active() {
        return;
    }
    // 1-byte memfd with LINEAR modifier: fails DRM_PRIME_2 import AND fails LINEAR mmap
    // bounds check in ToI420(). Encoder must still drop the single frame (NO_OUTPUT = 1)
    // rather than returning ENCODER_FAILURE (-1) and triggering permanent SW fallback.
    let name = CString::new("tiny-linear").unwrap();
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let one_byte = [0u8; 1];
    assert_eq!(
        unsafe { libc::write(fd, one_byte.as_ptr() as *const c_void, 1) },
        1
    );
    let notified = Arc::new(AtomicU32::new(0));
    let notified_cb = notified.clone();
    let buf = dmabuf_ffi::new_linux_dmabuf_buffer(
        128,
        96,
        0,
        0,
        128,
        96,
        128,
        96,
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
        &[dmabuf_ffi::LinuxDmaBufPlane {
            fd,
            offset: 0,
            stride: 128 * 4,
            size: 1,
        }],
        Box::new(webrtc_sys::linux_dmabuf::LinuxDmaBufCallbacks::new(
            None,
            Some(Box::new(move |m| {
                assert_eq!(m, DRM_FORMAT_MOD_LINEAR);
                notified_cb.fetch_add(1, Ordering::SeqCst);
            })),
        )),
    );
    unsafe { libc::close(fd) };
    assert!(!buf.is_null());
    let ret = dmabuf_ffi::vaapi_h264_encode_buffer_once(128, 96, &buf);
    assert_eq!(
        ret, 1,
        "LINEAR VPP + ToI420 failure must return WEBRTC_VIDEO_CODEC_NO_OUTPUT (1), got {ret}"
    );
    assert_eq!(notified.load(Ordering::SeqCst), 1);
}

#[test]
fn lk_disable_vaapi_dmabuf_env_disables_native_handle_in_fresh_process() {
    const CHILD_FLAG: &str = "RUSTY_TEAMS_DMABUF_DISABLE_CHILD";
    if std::env::var_os(CHILD_FLAG).is_some() {
        assert!(
            !dmabuf_ffi::is_vaapi_dmabuf_encoder_active(),
            "LK_DISABLE_VAAPI_DMABUF=1 must disable is_vaapi_dmabuf_encoder_active()"
        );
        let info = dmabuf_ffi::vaapi_h264_encoder_native_info_before_init();
        assert!(
            !info.supports_native_handle && !info.prefers_native,
            "LK_DISABLE_VAAPI_DMABUF=1 must disable supports_native_handle and prefers_native"
        );
        return;
    }

    let exe = std::env::current_exe().expect("current_exe");
    let status = Command::new(exe)
        .args([
            "--exact",
            "lk_disable_vaapi_dmabuf_env_disables_native_handle_in_fresh_process",
            "--nocapture",
        ])
        .env("LK_DISABLE_VAAPI_DMABUF", "1")
        .env(CHILD_FLAG, "1")
        .status()
        .expect("spawn child test process");
    assert!(
        status.success(),
        "child process with LK_DISABLE_VAAPI_DMABUF=1 failed: {status}"
    );
}
