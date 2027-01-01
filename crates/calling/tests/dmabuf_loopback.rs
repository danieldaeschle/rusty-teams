#![cfg(target_os = "linux")]

use std::ffi::{CString, c_char, c_int, c_uint, c_void};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use calling::blur::BlurSettings;
use calling::mask::Mask;
use calling::presenter_mode::{Cutout, PresenterMode};
use calling::screen::{ScreenFrame, fit_share_size};
use calling::video_frame::{VideoHub, VideoKey, VideoPicture};
use calling::video_layout::VideoRouter;
use calling::video_receive::{VideoCounters, spawn_video_pump};
use calling::video_send::LocalSink;
use calling::{CallUpdate, devices::shared_factory};
use libwebrtc::native::yuv_helper::{argb_scale, argb_to_i420};
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
use libwebrtc::prelude::*;
use libwebrtc::rtp_parameters::DegradationPreference;
use libwebrtc::rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit};
use libwebrtc::stats::RtcStats;
use libwebrtc::video_frame::native::NativeBuffer;
use libwebrtc::video_frame::{I420Buffer, VideoBuffer};
use libwebrtc::video_source::VideoResolution;
use libwebrtc::video_source::native::NativeVideoSource;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use webrtc_sys::linux_dmabuf::{
    DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    LinuxDmaBufCallbacks, ffi as dmabuf_ffi,
};

const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS: u64 = 0x0100_0000_0000_000d;
const WEBRTC_VIDEO_CODEC_OK: i32 = 0;
const WEBRTC_VIDEO_CODEC_NO_OUTPUT: i32 = 1;

const GBM_BO_USE_RENDERING: u32 = 1 << 2;
const GBM_BO_USE_LINEAR: u32 = 1 << 4;
const GBM_BO_TRANSFER_WRITE: u32 = 1 << 1;

#[repr(C)]
struct GbmDevice {
    _private: [u8; 0],
}

#[repr(C)]
struct GbmBo {
    _private: [u8; 0],
}

struct GbmLoader {
    _handle: *mut c_void,
    create_device: unsafe extern "C" fn(c_int) -> *mut GbmDevice,
    device_destroy: unsafe extern "C" fn(*mut GbmDevice),
    bo_create: unsafe extern "C" fn(*mut GbmDevice, u32, u32, u32, u32) -> *mut GbmBo,
    bo_create_with_modifiers: Option<
        unsafe extern "C" fn(*mut GbmDevice, u32, u32, u32, *const u64, c_uint) -> *mut GbmBo,
    >,
    bo_create_with_modifiers2: Option<
        unsafe extern "C" fn(*mut GbmDevice, u32, u32, u32, *const u64, c_uint, u32) -> *mut GbmBo,
    >,
    bo_destroy: unsafe extern "C" fn(*mut GbmBo),
    bo_map: unsafe extern "C" fn(
        *mut GbmBo,
        u32,
        u32,
        u32,
        u32,
        u32,
        *mut u32,
        *mut *mut c_void,
    ) -> *mut c_void,
    bo_unmap: unsafe extern "C" fn(*mut GbmBo, *mut c_void),
    bo_get_plane_count: Option<unsafe extern "C" fn(*mut GbmBo) -> c_int>,
    bo_get_fd: unsafe extern "C" fn(*mut GbmBo) -> c_int,
    bo_get_fd_for_plane: Option<unsafe extern "C" fn(*mut GbmBo, c_int) -> c_int>,
    bo_get_stride: unsafe extern "C" fn(*mut GbmBo) -> u32,
    bo_get_stride_for_plane: Option<unsafe extern "C" fn(*mut GbmBo, c_int) -> u32>,
    bo_get_offset: Option<unsafe extern "C" fn(*mut GbmBo, c_int) -> u32>,
    bo_get_modifier: Option<unsafe extern "C" fn(*mut GbmBo) -> u64>,
}

unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    let sym = unsafe { libc::dlsym(handle, name.as_ptr() as *const c_char) };
    if sym.is_null() {
        None
    } else {
        Some(unsafe { std::mem::transmute_copy(&sym) })
    }
}

impl GbmLoader {
    fn open() -> Option<Self> {
        unsafe {
            let handle = libc::dlopen(
                b"libgbm.so.1\0".as_ptr() as *const c_char,
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return None;
            }
            Some(Self {
                _handle: handle,
                create_device: load_sym(handle, b"gbm_create_device\0")?,
                device_destroy: load_sym(handle, b"gbm_device_destroy\0")?,
                bo_create: load_sym(handle, b"gbm_bo_create\0")?,
                bo_create_with_modifiers: load_sym(handle, b"gbm_bo_create_with_modifiers\0"),
                bo_create_with_modifiers2: load_sym(handle, b"gbm_bo_create_with_modifiers2\0"),
                bo_destroy: load_sym(handle, b"gbm_bo_destroy\0")?,
                bo_map: load_sym(handle, b"gbm_bo_map\0")?,
                bo_unmap: load_sym(handle, b"gbm_bo_unmap\0")?,
                bo_get_plane_count: load_sym(handle, b"gbm_bo_get_plane_count\0"),
                bo_get_fd: load_sym(handle, b"gbm_bo_get_fd\0")?,
                bo_get_fd_for_plane: load_sym(handle, b"gbm_bo_get_fd_for_plane\0"),
                bo_get_stride: load_sym(handle, b"gbm_bo_get_stride\0")?,
                bo_get_stride_for_plane: load_sym(handle, b"gbm_bo_get_stride_for_plane\0"),
                bo_get_offset: load_sym(handle, b"gbm_bo_get_offset\0"),
                bo_get_modifier: load_sym(handle, b"gbm_bo_get_modifier\0"),
            })
        }
    }
}

struct RealGbmFrame {
    drm_fd: RawFd,
    gbm: *mut GbmDevice,
    bo: *mut GbmBo,
    loader: GbmLoader,
    width: u32,
    height: u32,
    drm_fourcc: u32,
    modifier: u64,
    planes: Vec<dmabuf_ffi::LinuxDmaBufPlane>,
}

// Only used sequentially on the test/benchmark driver task.
unsafe impl Send for RealGbmFrame {}

impl RealGbmFrame {
    fn allocate(
        width: u32,
        height: u32,
        drm_fourcc: u32,
        requested_modifier: u64,
        paint: impl FnOnce(&mut [u8], u32, u32, u32),
    ) -> Option<Self> {
        let loader = GbmLoader::open()?;
        let path = CString::new("/dev/dri/renderD128").ok()?;
        let drm_fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if drm_fd < 0 {
            return None;
        }
        let gbm = unsafe { (loader.create_device)(drm_fd) };
        if gbm.is_null() {
            unsafe { libc::close(drm_fd) };
            return None;
        }

        let bo = unsafe {
            let mut created = std::ptr::null_mut();
            if requested_modifier == DRM_FORMAT_MOD_LINEAR {
                if let Some(f) = loader.bo_create_with_modifiers2 {
                    created = f(
                        gbm,
                        width,
                        height,
                        drm_fourcc,
                        &requested_modifier,
                        1,
                        GBM_BO_USE_LINEAR,
                    );
                }
                if created.is_null() {
                    created = (loader.bo_create)(
                        gbm,
                        width,
                        height,
                        drm_fourcc,
                        GBM_BO_USE_RENDERING | GBM_BO_USE_LINEAR,
                    );
                }
            } else {
                if let Some(f) = loader.bo_create_with_modifiers2 {
                    created = f(gbm, width, height, drm_fourcc, &requested_modifier, 1, 0);
                }
                if created.is_null()
                    && let Some(f) = loader.bo_create_with_modifiers
                {
                    created = f(gbm, width, height, drm_fourcc, &requested_modifier, 1);
                }
            }
            created
        };
        if bo.is_null() {
            unsafe {
                (loader.device_destroy)(gbm);
                libc::close(drm_fd);
            }
            return None;
        }

        let mut map_stride = 0u32;
        let mut map_data = std::ptr::null_mut();
        let mapped = unsafe {
            (loader.bo_map)(
                bo,
                0,
                0,
                width,
                height,
                GBM_BO_TRANSFER_WRITE,
                &mut map_stride,
                &mut map_data,
            )
        };
        if mapped.is_null() {
            unsafe {
                (loader.bo_destroy)(bo);
                (loader.device_destroy)(gbm);
                libc::close(drm_fd);
            }
            return None;
        }
        let slice = unsafe {
            std::slice::from_raw_parts_mut(mapped as *mut u8, (map_stride * height) as usize)
        };
        paint(slice, width, height, map_stride);
        unsafe { (loader.bo_unmap)(bo, map_data) };

        let actual_modifier =
            unsafe { loader.bo_get_modifier.map_or(requested_modifier, |f| f(bo)) };
        let plane_count = unsafe {
            loader
                .bo_get_plane_count
                .map_or(1, |f| f(bo).max(1) as usize)
        };
        let mut planes: Vec<dmabuf_ffi::LinuxDmaBufPlane> = Vec::with_capacity(plane_count);
        for p in 0..plane_count {
            let fd = unsafe {
                if let Some(f) = loader.bo_get_fd_for_plane {
                    f(bo, p as c_int)
                } else if p == 0 {
                    (loader.bo_get_fd)(bo)
                } else {
                    -1
                }
            };
            if fd < 0 {
                for existing in &planes {
                    unsafe { libc::close(existing.fd) };
                }
                unsafe {
                    (loader.bo_destroy)(bo);
                    (loader.device_destroy)(gbm);
                    libc::close(drm_fd);
                }
                return None;
            }
            let stride = unsafe {
                loader
                    .bo_get_stride_for_plane
                    .map_or_else(|| (loader.bo_get_stride)(bo), |f| f(bo, p as c_int))
            };
            let offset = unsafe { loader.bo_get_offset.map_or(0, |f| f(bo, p as c_int)) };
            planes.push(dmabuf_ffi::LinuxDmaBufPlane {
                fd,
                offset,
                stride,
                size: 0,
            });
        }

        Some(Self {
            drm_fd,
            gbm,
            bo,
            loader,
            width,
            height,
            drm_fourcc,
            modifier: actual_modifier,
            planes,
        })
    }

    fn make_native_buffer(
        &self,
        target_width: u32,
        target_height: u32,
        callbacks: Box<LinuxDmaBufCallbacks>,
    ) -> NativeBuffer {
        let sys = dmabuf_ffi::new_linux_dmabuf_buffer(
            self.width as i32,
            self.height as i32,
            0,
            0,
            self.width as i32,
            self.height as i32,
            target_width as i32,
            target_height as i32,
            self.drm_fourcc,
            self.modifier,
            &self.planes,
            callbacks,
        );
        NativeBuffer::from_sys_handle(sys).expect("LinuxDmaBufVideoFrameBuffer creation")
    }
}

impl Drop for RealGbmFrame {
    fn drop(&mut self) {
        for plane in &self.planes {
            if plane.fd >= 0 {
                unsafe { libc::close(plane.fd) };
            }
        }
        unsafe {
            (self.loader.bo_destroy)(self.bo);
            (self.loader.device_destroy)(self.gbm);
            libc::close(self.drm_fd);
        }
    }
}

/// Paints a deterministic 4-quadrant test pattern in BGRX (`DRM_FORMAT_XRGB8888`)
/// with a moving bright marker and configurable alpha byte.
/// - Top-Left: Red (R=220, G=20, B=20)
/// - Top-Right: Green (R=20, G=220, B=20)
/// - Bottom-Left: Blue (R=20, G=20, B=220)
/// - Bottom-Right: White (R=235, G=235, B=235)
fn paint_quadrants_bgrx(
    buf: &mut [u8],
    width: u32,
    height: u32,
    stride: u32,
    tick: u32,
    alpha_byte: u8,
) {
    let half_w = width / 2;
    let half_h = height / 2;
    let draw_marker = width >= 128 && height >= 128;
    let marker_x = if draw_marker {
        ((tick * 17) % (width - 64)).max(16)
    } else {
        0
    };
    let marker_y = if draw_marker {
        ((tick * 11) % (height - 64)).max(16)
    } else {
        0
    };

    for row in 0..height {
        let row_base = (row * stride) as usize;
        for col in 0..width {
            let px = row_base + (col * 4) as usize;
            let in_marker = draw_marker
                && col >= marker_x
                && col < marker_x + 48
                && row >= marker_y
                && row < marker_y + 48;
            let (b, g, r) = if in_marker {
                (20u8, 220u8, 220u8) // yellow marker
            } else if row < half_h && col < half_w {
                (20u8, 20u8, 220u8) // Red
            } else if row < half_h && col >= half_w {
                (20u8, 220u8, 20u8) // Green
            } else if row >= half_h && col < half_w {
                (220u8, 20u8, 20u8) // Blue
            } else {
                (235u8, 235u8, 235u8) // White
            };
            buf[px] = b;
            buf[px + 1] = g;
            buf[px + 2] = r;
            buf[px + 3] = alpha_byte;
        }
    }
}

fn create_memfd_with_bytes(bytes: &[u8]) -> RawFd {
    let name = CString::new("dmabuf-test").unwrap();
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0, "memfd_create failed");
    let written = unsafe { libc::write(fd, bytes.as_ptr() as *const c_void, bytes.len()) };
    assert_eq!(written as usize, bytes.len());
    unsafe { libc::lseek(fd, 0, libc::SEEK_SET) };
    fd
}

fn process_cpu_time() -> Duration {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe {
        libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts);
    }
    Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
}

fn h264_constrained_baseline_only(
    capabilities: Vec<RtpCodecCapability>,
) -> Vec<RtpCodecCapability> {
    capabilities
        .into_iter()
        .filter(|codec| {
            if codec.mime_type.eq_ignore_ascii_case("video/rtx") {
                return true;
            }
            if !codec.mime_type.eq_ignore_ascii_case("video/h264") {
                return false;
            }
            codec
                .sdp_fmtp_line
                .as_deref()
                .is_some_and(|line| line.contains("profile-level-id=42e0"))
        })
        .collect()
}

fn sample_bgra(picture: &VideoPicture, x: u32, y: u32) -> (u8, u8, u8) {
    let idx = ((y * picture.width + x) * 4) as usize;
    (
        picture.bgra[idx],
        picture.bgra[idx + 1],
        picture.bgra[idx + 2],
    )
}

#[test]
fn linux_dmabuf_buffer_fd_ownership_crop_and_scale_to_i420_and_release_lifecycle() {
    let width = 64u32;
    let height = 48u32;
    let stride = width * 4 + 32; // padded stride to catch stride bugs
    let mut raw = vec![0u8; (stride * height) as usize];
    paint_quadrants_bgrx(&mut raw, width, height, stride, 0, 0xff);

    let orig_fd = create_memfd_with_bytes(&raw);
    let released = Arc::new(AtomicU32::new(0));
    let released_cb = released.clone();

    let plane = dmabuf_ffi::LinuxDmaBufPlane {
        fd: orig_fd,
        offset: 0,
        stride,
        size: 0, // exercise lseek(SEEK_END) size resolution
    };
    let sys = dmabuf_ffi::new_linux_dmabuf_buffer(
        width as i32,
        height as i32,
        0,
        0,
        width as i32,
        height as i32,
        width as i32,
        height as i32,
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
        &[plane],
        Box::new(LinuxDmaBufCallbacks::new(
            Some(Box::new(move || {
                released_cb.fetch_add(1, Ordering::SeqCst);
            })),
            None,
        )),
    );
    assert!(!sys.is_null(), "expected valid LinuxDmaBufVideoFrameBuffer");

    // Immediately close caller's fd to verify the buffer owns its own dup'd fd.
    unsafe { libc::close(orig_fd) };
    assert_eq!(released.load(Ordering::SeqCst), 0);

    // Lazy CropAndScale onto bottom-left (Blue) quadrant and scale down 2x.
    let cropped_sys = dmabuf_ffi::crop_and_scale_video_frame_buffer(
        &sys,
        0,
        (height / 2) as i32,
        (width / 2) as i32,
        (height / 2) as i32,
        16,
        12,
    );
    assert!(!cropped_sys.is_null());
    assert_eq!((cropped_sys.width(), cropped_sys.height()), (16, 12));

    // Drop the original handle; the cropped view must keep the backing alive.
    drop(sys);
    assert_eq!(released.load(Ordering::SeqCst), 0);

    let cropped_native = NativeBuffer::from_sys_handle(cropped_sys).expect("native view");
    let i420 = cropped_native
        .try_to_i420()
        .expect("LINEAR CropAndScale ToI420 must succeed after caller closed orig_fd");
    assert_eq!((i420.width(), i420.height()), (16, 12));
    // Pure blue in BT.601 limited range: Y≈41, U≈240, V≈110 (low R/G, high B).
    let (y_plane, u_plane, v_plane) = i420.data();
    let (sy, su, sv) = i420.strides();
    let y = y_plane[(6 * sy + 8) as usize];
    let u = u_plane[(3 * su + 4) as usize];
    let v = v_plane[(3 * sv + 4) as usize];
    assert!(
        (25..=65).contains(&y) && u > 200 && v < 130,
        "expected BT.601 blue in cropped quadrant, got Y={y} U={u} V={v}"
    );

    // Dropping the last view must fire on_release exactly once.
    drop(cropped_native);
    assert_eq!(released.load(Ordering::SeqCst), 1);

    // Invalid Create() calls must return null and NEVER invoke on_release.
    let bad_released = Arc::new(AtomicBool::new(false));
    let bad_cb = bad_released.clone();
    let bad = dmabuf_ffi::new_linux_dmabuf_buffer(
        64,
        48,
        0,
        0,
        64,
        48,
        64,
        48,
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
        &[dmabuf_ffi::LinuxDmaBufPlane {
            fd: -1,
            offset: 0,
            stride: 256,
            size: 12288,
        }],
        Box::new(LinuxDmaBufCallbacks::new(
            Some(Box::new(move || {
                bad_cb.store(true, Ordering::SeqCst);
            })),
            None,
        )),
    );
    assert!(bad.is_null());
    assert!(
        !bad_released.load(Ordering::SeqCst),
        "failed Create() must not fire on_release"
    );
}

#[tokio::test]
async fn standout_overlay_converts_native_only_when_cutout_is_active_and_skips_local_screen_hub() {
    let width = 320u32;
    let height = 180u32;
    let stride = width * 4;
    let mut raw = vec![0u8; (stride * height) as usize];
    paint_quadrants_bgrx(&mut raw, width, height, stride, 0, 0xff);
    let fd = create_memfd_with_bytes(&raw);

    let make_buf = || {
        let sys = dmabuf_ffi::new_linux_dmabuf_buffer(
            width as i32,
            height as i32,
            0,
            0,
            width as i32,
            height as i32,
            width as i32,
            height as i32,
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
            &[dmabuf_ffi::LinuxDmaBufPlane {
                fd,
                offset: 0,
                stride,
                size: 0,
            }],
            Box::new(LinuxDmaBufCallbacks::empty()),
        );
        NativeBuffer::from_sys_handle(sys).unwrap()
    };

    let (tx, _rx) = mpsc::unbounded_channel();
    let hub = VideoHub::new(tx);
    let source = NativeVideoSource::new(VideoResolution { width, height }, true);
    let blur = Arc::new(BlurSettings::default());
    let size_slot = Arc::new(AtomicU64::new(0));
    let mut sink = LocalSink::new(source, None)
        .with_presenter(blur.clone())
        .reporting_size(size_slot.clone());

    // Inactive standout: native buffer passes straight through and reports size without publishing to hub.
    sink.push_screen(ScreenFrame::Native(make_buf()));
    let packed = size_slot.load(Ordering::Relaxed);
    assert_eq!(((packed >> 32) as u32, packed as u32), (width, height));
    assert!(hub.drain().is_empty());

    // Active standout with a cutout converts native to I420 and blends without panicking.
    blur.set_sent_camera(Some(Arc::default()));
    blur.set_presenter_mode(PresenterMode::Standout);
    let mut cam = I420Buffer::new_black(320, 180);
    cam.data_mut().0.fill(235);
    let cutout = Cutout::from_camera(
        &mut cam,
        &Mask::filled(160, 90, 1.0),
        PresenterMode::Standout,
    )
    .map(Arc::new);
    blur.set_cutout(cutout);
    sink.push_screen(ScreenFrame::Native(make_buf()));

    unsafe { libc::close(fd) };
}

#[test]
fn vaapi_modifier_probe_rejects_mtl_rc_ccs_and_keeps_valid_modifiers() {
    if !dmabuf_ffi::is_vaapi_dmabuf_encoder_active() {
        eprintln!("skipping hardware VA-API modifier probe test (no active VA-API encoder)");
        return;
    }

    let probed = dmabuf_ffi::probe_vaapi_dmabuf_modifiers(DRM_FORMAT_XRGB8888);
    eprintln!("Probed XRGB8888 VA-API modifiers: {:x?}", probed);
    assert!(
        !probed.is_empty(),
        "expected at least one verified VA-API modifier for XRGB8888"
    );
    assert!(
        !probed.contains(&I915_FORMAT_MOD_4_TILED_MTL_RC_CCS),
        "Intel MTL RC_CCS modifier (0x010000000000000d) must be filtered out"
    );

    let filtered = dmabuf_ffi::filter_vaapi_dmabuf_modifiers(
        DRM_FORMAT_XRGB8888,
        &[I915_FORMAT_MOD_4_TILED_MTL_RC_CCS, DRM_FORMAT_MOD_LINEAR],
    );
    eprintln!("Filtered [MTL_RC_CCS, LINEAR] -> {:x?}", filtered);
    assert!(
        !filtered.contains(&I915_FORMAT_MOD_4_TILED_MTL_RC_CCS),
        "explicit probe must reject MTL_RC_CCS"
    );
    assert!(
        filtered.contains(&DRM_FORMAT_MOD_LINEAR),
        "explicit probe must accept DRM_FORMAT_MOD_LINEAR"
    );
}

#[test]
fn vaapi_h264_encoder_native_info_before_init_and_runtime_vpp_failure_handling() {
    if !dmabuf_ffi::is_vaapi_dmabuf_encoder_active() {
        eprintln!("skipping hardware VA-API encoder native-handle test (no active VA-API encoder)");
        return;
    }

    // Finding #2: GetEncoderInfo() MUST report native handle support BEFORE InitEncode().
    let pre_init = dmabuf_ffi::vaapi_h264_encoder_native_info_before_init();
    assert!(pre_init.available);
    assert!(
        pre_init.supports_native_handle,
        "VAAPIH264EncoderWrapper::GetEncoderInfo() must report supports_native_handle=true before InitEncode()"
    );
    assert!(
        pre_init.prefers_native,
        "VAAPIH264EncoderWrapper::GetEncoderInfo() must prefer kNative before InitEncode()"
    );

    // Finding #3 (tiled runtime failure): non-LINEAR buffer that fails VPP must notify
    // failure callback and return WEBRTC_VIDEO_CODEC_NO_OUTPUT (-5) without SW fallback.
    let w = 256u32;
    let h = 144u32;
    let stride = w * 4;
    let mut raw = vec![0u8; (stride * h) as usize];
    paint_quadrants_bgrx(&mut raw, w, h, stride, 0, 0xff);
    let memfd = create_memfd_with_bytes(&raw);

    let failed_mod = Arc::new(AtomicU64::new(DRM_FORMAT_MOD_INVALID));
    let failed_mod_cb = failed_mod.clone();
    let bogus_tiled = dmabuf_ffi::new_linux_dmabuf_buffer(
        w as i32,
        h as i32,
        0,
        0,
        w as i32,
        h as i32,
        w as i32,
        h as i32,
        DRM_FORMAT_XRGB8888,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
        &[dmabuf_ffi::LinuxDmaBufPlane {
            fd: memfd,
            offset: 0,
            stride,
            size: 0,
        }],
        Box::new(LinuxDmaBufCallbacks::new(
            None,
            Some(Box::new(move |m| {
                failed_mod_cb.store(m, Ordering::SeqCst);
            })),
        )),
    );
    let tiled_ret = dmabuf_ffi::vaapi_h264_encode_buffer_once(w as i32, h as i32, &bogus_tiled);
    assert_eq!(
        tiled_ret, WEBRTC_VIDEO_CODEC_NO_OUTPUT,
        "tiled VPP rejection must drop single frame with NO_OUTPUT (1), got {tiled_ret}"
    );
    assert_eq!(
        failed_mod.load(Ordering::SeqCst),
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
        "tiled VPP rejection must notify failure callback with rejected modifier"
    );

    // Finding #3 (LINEAR runtime failure): LINEAR memfd fails DRM_PRIME_2 import, notifies
    // callback with 0, and falls back to mmap ToI420() + CPU upload -> WEBRTC_VIDEO_CODEC_OK!
    let linear_fail_calls = Arc::new(AtomicU32::new(0));
    let linear_cb = linear_fail_calls.clone();
    let linear_memfd = dmabuf_ffi::new_linux_dmabuf_buffer(
        w as i32,
        h as i32,
        0,
        0,
        w as i32,
        h as i32,
        w as i32,
        h as i32,
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
        &[dmabuf_ffi::LinuxDmaBufPlane {
            fd: memfd,
            offset: 0,
            stride,
            size: 0,
        }],
        Box::new(LinuxDmaBufCallbacks::new(
            None,
            Some(Box::new(move |m| {
                assert_eq!(m, DRM_FORMAT_MOD_LINEAR);
                linear_cb.fetch_add(1, Ordering::SeqCst);
            })),
        )),
    );
    let linear_ret = dmabuf_ffi::vaapi_h264_encode_buffer_once(w as i32, h as i32, &linear_memfd);
    assert_eq!(
        linear_ret, WEBRTC_VIDEO_CODEC_OK,
        "LINEAR VPP failure must fall back to mmap ToI420() and succeed, got {linear_ret}"
    );
    assert_eq!(linear_fail_calls.load(Ordering::SeqCst), 1);
    unsafe { libc::close(memfd) };

    // Real GBM XRGB8888 (preferred tiled modifier + LINEAR) and ARGB8888 (alpha=0x00)
    // must encode cleanly with zero failures AND tiled ToI420() via VA-API VPP must preserve colors!
    let probed = dmabuf_ffi::probe_vaapi_dmabuf_modifiers(DRM_FORMAT_XRGB8888);
    let preferred_mod = probed[0];
    let gbm_tiled = RealGbmFrame::allocate(
        w,
        h,
        DRM_FORMAT_XRGB8888,
        preferred_mod,
        |buf, bw, bh, st| {
            paint_quadrants_bgrx(buf, bw, bh, st, 0, 0x00);
        },
    )
    .expect("allocate real tiled GBM BO");

    let vpp_failures = Arc::new(AtomicU32::new(0));
    let vpp_cb = vpp_failures.clone();
    let tiled_native = gbm_tiled.make_native_buffer(
        w,
        h,
        Box::new(LinuxDmaBufCallbacks::new(
            None,
            Some(Box::new(move |_| {
                vpp_cb.fetch_add(1, Ordering::SeqCst);
            })),
        )),
    );
    let ret = dmabuf_ffi::vaapi_h264_encode_buffer_once(
        w as i32,
        h as i32,
        tiled_native.as_ref().sys_handle(),
    );
    assert_eq!(ret, WEBRTC_VIDEO_CODEC_OK);
    assert_eq!(
        vpp_failures.load(Ordering::SeqCst),
        0,
        "real GBM BO with probed modifier 0x{preferred_mod:x} must encode via VPP without failure"
    );

    // Tiled ToI420() fallback via VA-API VPP + vaGetImage: verify Red & Blue quadrant YUV.
    let tiled_i420 = tiled_native
        .try_to_i420()
        .expect("tiled GBM ToI420() via VA-API VPP must succeed");
    assert_eq!((tiled_i420.width(), tiled_i420.height()), (w, h));
    let (y_p, u_p, v_p) = tiled_i420.data();
    let (sy, su, sv) = tiled_i420.strides();
    // Top-left red quadrant (64, 36): Y≈76, U≈93, V≈226
    let ry = y_p[(36 * sy + 64) as usize];
    let ru = u_p[(18 * su + 32) as usize];
    let rv = v_p[(18 * sv + 32) as usize];
    assert!(
        (60..=95).contains(&ry) && (75..=115).contains(&ru) && rv > 205,
        "tiled VA-API VPP ToI420 red pixel mismatch: Y={ry} U={ru} V={rv}"
    );

    // Also test ARGB8888 with alpha=0x00 (common Wayland desktop opaque frame):
    // make sure VPP does not zero out RGB pixels via alpha blending!
    if let Some(gbm_argb) = RealGbmFrame::allocate(
        w,
        h,
        DRM_FORMAT_ARGB8888,
        preferred_mod,
        |buf, bw, bh, st| {
            paint_quadrants_bgrx(buf, bw, bh, st, 0, 0x00);
        },
    ) {
        let argb_native =
            gbm_argb.make_native_buffer(w, h, Box::new(LinuxDmaBufCallbacks::empty()));
        assert_eq!(
            dmabuf_ffi::vaapi_h264_encode_buffer_once(
                w as i32,
                h as i32,
                argb_native.as_ref().sys_handle(),
            ),
            WEBRTC_VIDEO_CODEC_OK
        );
        let argb_i420 = argb_native
            .try_to_i420()
            .expect("tiled ARGB8888 (alpha=0x00) VPP ToI420 must succeed");
        let (ay, au, av) = argb_i420.data();
        let (asy, asu, asv) = argb_i420.strides();
        let ry = ay[(36 * asy + 64) as usize];
        let ru = au[(18 * asu + 32) as usize];
        let rv = av[(18 * asv + 32) as usize];
        assert!(
            (60..=95).contains(&ry) && (75..=115).contains(&ru) && rv > 205,
            "ARGB8888 (alpha=0x00) VPP must preserve opaque RGB instead of alpha-blending to black: Y={ry} U={ru} V={rv}"
        );
    }
}

struct LoopbackBenchResult {
    frames_sent: u32,
    frames_encoded: u32,
    frames_decoded: u32,
    wall_ms_per_frame: f64,
    cpu_ms_per_frame: f64,
    total_encode_time_s: f64,
    encoder_implementation: String,
    last_picture: VideoPicture,
}

enum BenchInputMode {
    CpuI420,
    DmaBuf { modifier: u64 },
}

async fn run_h264_screen_loopback(
    label: &str,
    src_width: u32,
    src_height: u32,
    target_width: u32,
    target_height: u32,
    num_frames: u32,
    mode: BenchInputMode,
) -> LoopbackBenchResult {
    let factory = shared_factory();
    let sender = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();
    let receiver = factory
        .create_peer_connection(RtcConfiguration::default())
        .unwrap();

    let (to_receiver, mut for_receiver) = mpsc::unbounded_channel::<IceCandidate>();
    let (to_sender, mut for_sender) = mpsc::unbounded_channel::<IceCandidate>();
    sender.on_ice_candidate(Some(Box::new(move |candidate| {
        let _ = to_receiver.send(candidate);
    })));
    receiver.on_ice_candidate(Some(Box::new(move |candidate| {
        let _ = to_sender.send(candidate);
    })));
    let (track_sender, mut tracks) = mpsc::unbounded_channel::<RtcVideoTrack>();
    receiver.on_track(Some(Box::new(move |event| {
        if let MediaStreamTrack::Video(track) = event.track {
            let _ = track_sender.send(track);
        }
    })));

    let source = NativeVideoSource::new(
        VideoResolution {
            width: target_width,
            height: target_height,
        },
        true,
    );
    let track = factory.create_video_track("screen", source.clone());
    let transceiver = sender
        .add_transceiver(
            MediaStreamTrack::Video(track),
            RtpTransceiverInit {
                direction: RtpTransceiverDirection::SendOnly,
                stream_ids: vec!["screen".into()],
                send_encodings: Vec::new(),
            },
        )
        .unwrap();
    let preferred = h264_constrained_baseline_only(
        factory.get_rtp_sender_capabilities(MediaType::Video).codecs,
    );
    transceiver.set_codec_preferences(preferred).unwrap();

    let offer = sender.create_offer(OfferOptions::default()).await.unwrap();
    sender.set_local_description(offer.clone()).await.unwrap();
    receiver.set_remote_description(offer).await.unwrap();
    let answer = receiver
        .create_answer(AnswerOptions::default())
        .await
        .unwrap();
    receiver
        .set_local_description(answer.clone())
        .await
        .unwrap();
    sender.set_remote_description(answer).await.unwrap();

    // Match real screen share sender parameters (MaintainResolution, 30 fps, 4 Mbps).
    let rtp_sender = transceiver.sender();
    let mut params = rtp_sender.parameters();
    params.set_degradation_preference(DegradationPreference::MaintainResolution);
    for encoding in &mut params.encodings {
        encoding.max_framerate = Some(30.0);
        encoding.max_bitrate = Some(4_000_000);
    }
    let _ = rtp_sender.set_parameters(params);

    let sender_relay = sender.clone();
    let receiver_relay = receiver.clone();
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(candidate) = for_receiver.recv() => { let _ = receiver_relay.add_ice_candidate(candidate).await; }
                Some(candidate) = for_sender.recv() => { let _ = sender_relay.add_ice_candidate(candidate).await; }
                else => break,
            }
        }
    });

    let remote_track = timeout(Duration::from_secs(15), tracks.recv())
        .await
        .expect("video track")
        .expect("track");
    let (updates, mut ready) = mpsc::unbounded_channel();
    let hub = VideoHub::new(updates);
    let router = VideoRouter::default();
    router.set("0", Some(VideoKey::Screen));
    let counters = Arc::new(VideoCounters::default());
    let pump = spawn_video_pump(
        remote_track,
        "0".into(),
        router,
        hub.clone(),
        counters.clone(),
    );

    // Pre-allocate 4 ring buffers to simulate PipeWire's buffer pool (outside timed region).
    const POOL_LEN: usize = 4;
    let mut cpu_pool: Vec<Vec<u8>> = Vec::new();
    let mut gbm_pool: Vec<RealGbmFrame> = Vec::new();
    match mode {
        BenchInputMode::CpuI420 => {
            for i in 0..POOL_LEN {
                let mut bgra = vec![0u8; (src_width * src_height * 4) as usize];
                paint_quadrants_bgrx(
                    &mut bgra,
                    src_width,
                    src_height,
                    src_width * 4,
                    i as u32,
                    0xff,
                );
                cpu_pool.push(bgra);
            }
        }
        BenchInputMode::DmaBuf { modifier } => {
            for i in 0..POOL_LEN {
                let bo = RealGbmFrame::allocate(
                    src_width,
                    src_height,
                    DRM_FORMAT_XRGB8888,
                    modifier,
                    |buf, bw, bh, st| {
                        paint_quadrants_bgrx(buf, bw, bh, st, i as u32, 0xff);
                    },
                )
                .unwrap_or_else(|| {
                    panic!(
                        "failed to allocate GBM BO {src_width}x{src_height} modifier=0x{modifier:x}"
                    )
                });
                gbm_pool.push(bo);
            }
        }
    }

    // Drain collector task so receiver never backs up.
    let last_pic: Arc<std::sync::Mutex<Option<VideoPicture>>> = Arc::default();
    let last_pic_writer = last_pic.clone();
    let hub_reader = hub.clone();
    let collector = tokio::spawn(async move {
        while let Some(CallUpdate::VideoReady) = ready.recv().await {
            for (_key, picture) in hub_reader.drain() {
                if let Ok(mut slot) = last_pic_writer.lock() {
                    *slot = Some((*picture).clone());
                }
            }
        }
    });

    let mut sink = LocalSink::new(source, None);
    // Warm up ICE + encoder initialization + BWE ramp with 10 frames so we measure steady-state encode.
    for tick in 0..10u32 {
        match mode {
            BenchInputMode::CpuI420 => {
                let src = &cpu_pool[(tick as usize) % POOL_LEN];
                let i420 = cpu_share_frame(src, src_width, src_height, target_width, target_height);
                sink.push_screen(ScreenFrame::I420(i420));
            }
            BenchInputMode::DmaBuf { .. } => {
                let native = gbm_pool[(tick as usize) % POOL_LEN].make_native_buffer(
                    target_width,
                    target_height,
                    Box::new(LinuxDmaBufCallbacks::empty()),
                );
                sink.push_screen(ScreenFrame::Native(native));
            }
        }
        sleep(Duration::from_millis(33)).await;
    }

    // Wait until at least one warmup frame reaches the receiver before timing.
    let wait_warmup = timeout(Duration::from_secs(10), async {
        loop {
            if last_pic.lock().unwrap().is_some() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(wait_warmup.is_ok(), "{label}: warmup frame never decoded");

    let mut base_encoded = 0u32;
    let mut base_encode_time = 0.0f64;
    for entry in sender.get_stats().await.unwrap() {
        if let RtcStats::OutboundRtp(outbound) = entry
            && outbound.stream.kind == "video"
        {
            base_encoded = outbound.outbound.frames_encoded;
            base_encode_time = outbound.outbound.total_encode_time;
        }
    }

    let wall_start = Instant::now();
    let cpu_start = process_cpu_time();
    let vpp_failures = Arc::new(AtomicU32::new(0));

    for tick in 0..num_frames {
        match mode {
            BenchInputMode::CpuI420 => {
                let src = &cpu_pool[(tick as usize) % POOL_LEN];
                let i420 = cpu_share_frame(src, src_width, src_height, target_width, target_height);
                sink.push_screen(ScreenFrame::I420(i420));
            }
            BenchInputMode::DmaBuf { .. } => {
                let fail_counter = vpp_failures.clone();
                let native = gbm_pool[(tick as usize) % POOL_LEN].make_native_buffer(
                    target_width,
                    target_height,
                    Box::new(LinuxDmaBufCallbacks::new(
                        None,
                        Some(Box::new(move |_| {
                            fail_counter.fetch_add(1, Ordering::SeqCst);
                        })),
                    )),
                );
                sink.push_screen(ScreenFrame::Native(native));
            }
        }
        // 30 fps cadence (33.3 ms) matching Motion screen share.
        sleep(Duration::from_millis(33)).await;
    }

    // Wait briefly for the final frame to finish encoding.
    sleep(Duration::from_millis(120)).await;
    let wall_elapsed = wall_start.elapsed();
    let cpu_elapsed = process_cpu_time().saturating_sub(cpu_start);

    assert_eq!(
        vpp_failures.load(Ordering::SeqCst),
        0,
        "{label}: unexpected VA-API VPP failure during DMA-BUF loopback"
    );

    let mut encoder_implementation = String::new();
    let mut end_encoded = 0u32;
    let mut end_encode_time = 0.0f64;
    for entry in sender.get_stats().await.unwrap() {
        if let RtcStats::OutboundRtp(outbound) = entry
            && outbound.stream.kind == "video"
        {
            encoder_implementation = outbound.outbound.encoder_implementation;
            end_encoded = outbound.outbound.frames_encoded;
            end_encode_time = outbound.outbound.total_encode_time;
        }
    }

    let mut frames_decoded = 0u32;
    for entry in receiver.get_stats().await.unwrap() {
        if let RtcStats::InboundRtp(inbound) = entry
            && inbound.stream.kind == "video"
        {
            frames_decoded = inbound.inbound.frames_decoded;
        }
    }

    let delta_encoded = end_encoded.saturating_sub(base_encoded).max(1);
    let delta_encode_time = (end_encode_time - base_encode_time).max(0.0);
    let picture = last_pic.lock().unwrap().clone().expect("decoded picture");

    collector.abort();
    pump.abort();
    relay.abort();
    let _ = collector.await;
    let _ = pump.await;
    let _ = relay.await;
    sender.close();
    receiver.close();

    LoopbackBenchResult {
        frames_sent: num_frames,
        frames_encoded: delta_encoded,
        frames_decoded,
        wall_ms_per_frame: wall_elapsed.as_secs_f64() * 1000.0 / f64::from(delta_encoded),
        cpu_ms_per_frame: cpu_elapsed.as_secs_f64() * 1000.0 / f64::from(delta_encoded),
        total_encode_time_s: delta_encode_time,
        encoder_implementation,
        last_picture: picture,
    }
}

fn cpu_share_frame(bgra: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> I420Buffer {
    let mut scaled_storage;
    let (src_bytes, src_stride) = if (dst_w, dst_h) != (src_w, src_h) {
        scaled_storage = vec![0u8; (dst_w * dst_h * 4) as usize];
        argb_scale(
            bgra,
            src_w * 4,
            src_w as i32,
            src_h as i32,
            &mut scaled_storage,
            dst_w * 4,
            dst_w as i32,
            dst_h as i32,
        );
        (scaled_storage.as_slice(), dst_w * 4)
    } else {
        (bgra, src_w * 4)
    };
    let mut i420 = I420Buffer::new(dst_w, dst_h);
    let (sy, su, sv) = i420.strides();
    let (py, pu, pv) = i420.data_mut();
    argb_to_i420(
        src_bytes,
        src_stride,
        py,
        sy,
        pu,
        su,
        pv,
        sv,
        dst_w as i32,
        dst_h as i32,
    );
    i420
}

fn assert_bt601_quadrants_and_padding(
    label: &str,
    pic: &VideoPicture,
    expected_w: u32,
    expected_h: u32,
) {
    assert_eq!(
        (pic.width, pic.height),
        (expected_w, expected_h),
        "{label}: decoded resolution mismatch"
    );

    // Sample well inside each quadrant (away from borders & moving marker).
    let (rb, rg, rr) = sample_bgra(pic, expected_w / 4, expected_h / 4);
    let (gb, gg, gr) = sample_bgra(pic, 3 * expected_w / 4, expected_h / 4);
    let (bb, bg, br) = sample_bgra(pic, expected_w / 4, 3 * expected_h / 4);
    let (wb, wg, wr) = sample_bgra(pic, 3 * expected_w / 4, 3 * expected_h / 4);

    assert!(
        rr > 180 && rg < 65 && rb < 65,
        "{label}: Top-Left RED quadrant inaccurate (BGR=({rb},{rg},{rr}))"
    );
    assert!(
        gg > 180 && gr < 65 && gb < 65,
        "{label}: Top-Right GREEN quadrant inaccurate (BGR=({gb},{gg},{gr}))"
    );
    assert!(
        bb > 180 && br < 65 && bg < 65,
        "{label}: Bottom-Left BLUE quadrant inaccurate (BGR=({bb},{bg},{br}))"
    );
    assert!(
        wr > 200 && wg > 200 && wb > 200,
        "{label}: Bottom-Right WHITE quadrant inaccurate (BGR=({wb},{wg},{wr}))"
    );

    // Verify bottom-most row (row 1079 for 1080p, adjacent to 1088 macroblock padding)
    // is clean White on the right and clean Blue on the left (no green/garbage padding bleed).
    let bottom_row = expected_h - 1;
    let (bl_b, bl_g, bl_r) = sample_bgra(pic, expected_w / 4, bottom_row);
    let (br_b, br_g, br_r) = sample_bgra(pic, 3 * expected_w / 4, bottom_row);
    assert!(
        bl_b > 170 && bl_g < 75 && bl_r < 75,
        "{label}: bottom row left (y={bottom_row}) macroblock bleed: BGR=({bl_b},{bl_g},{bl_r})"
    );
    assert!(
        br_r > 190 && br_g > 190 && br_b > 190,
        "{label}: bottom row right (y={bottom_row}) macroblock bleed: BGR=({br_b},{br_g},{br_r})"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dmabuf_webrtc_h264_loopback_accuracy_and_benchmark() {
    if !dmabuf_ffi::is_vaapi_dmabuf_encoder_active() {
        eprintln!(
            "skipping real hardware DMA-BUF WebRTC loopback benchmark (no active VA-API encoder)"
        );
        return;
    }

    const I915_FORMAT_MOD_4_TILED: u64 = 0x0100_0000_0000_0009;
    let probed = dmabuf_ffi::probe_vaapi_dmabuf_modifiers(DRM_FORMAT_XRGB8888);
    assert!(!probed.is_empty());
    let tiled_mod = if probed.contains(&I915_FORMAT_MOD_4_TILED) {
        I915_FORMAT_MOD_4_TILED
    } else {
        probed
            .iter()
            .copied()
            .find(|&m| m != DRM_FORMAT_MOD_LINEAR)
            .unwrap_or(DRM_FORMAT_MOD_LINEAR)
    };

    let (fit_1440_w, fit_1440_h) = fit_share_size(2560, 1440, 8160);
    const FRAMES: u32 = 45;
    let scenarios = [
        (
            "1080p CPU I420 baseline",
            1920,
            1080,
            1920,
            1080,
            BenchInputMode::CpuI420,
        ),
        (
            "1080p DMA-BUF LINEAR -> VA-API VPP",
            1920,
            1080,
            1920,
            1080,
            BenchInputMode::DmaBuf {
                modifier: DRM_FORMAT_MOD_LINEAR,
            },
        ),
        (
            "1080p DMA-BUF 4_TILED -> VA-API VPP",
            1920,
            1080,
            1920,
            1080,
            BenchInputMode::DmaBuf {
                modifier: tiled_mod,
            },
        ),
        (
            "1440p->1080p CPU scale+I420 baseline",
            2560,
            1440,
            1920,
            1080,
            BenchInputMode::CpuI420,
        ),
        (
            "1440p->1080p DMA-BUF 4_TILED -> VA-API VPP",
            2560,
            1440,
            1920,
            1080,
            BenchInputMode::DmaBuf {
                modifier: tiled_mod,
            },
        ),
        (
            "1440p->fit_share_size DMA-BUF 4_TILED (AdaptedVideoTrackSource 4px align)",
            2560,
            1440,
            fit_1440_w,
            fit_1440_h,
            BenchInputMode::DmaBuf {
                modifier: tiled_mod,
            },
        ),
    ];

    eprintln!(
        "\n=== Real WebRTC H.264 Loopback Benchmark (/dev/dri/renderD128, tiled_mod=0x{tiled_mod:x}) ==="
    );
    let mut results = Vec::new();
    for (label, sw, sh, tw, th, mode) in scenarios {
        let res = run_h264_screen_loopback(label, sw, sh, tw, th, FRAMES, mode).await;
        let encode_ms_per_frame = res.total_encode_time_s * 1000.0 / f64::from(res.frames_encoded);
        eprintln!(
            "[{label}] impl='{}' sent={} encoded={} decoded={} | cpu={:.2} ms/f | wall={:.2} ms/f | totalEncodeTime={:.4}s ({:.2} ms/f)",
            res.encoder_implementation,
            res.frames_sent,
            res.frames_encoded,
            res.frames_decoded,
            res.cpu_ms_per_frame,
            res.wall_ms_per_frame,
            res.total_encode_time_s,
            encode_ms_per_frame,
        );
        assert!(
            res.encoder_implementation.contains("VAAPI"),
            "{label}: expected VAAPI encoderImplementation, got '{}'",
            res.encoder_implementation
        );
        assert!(
            res.frames_encoded >= FRAMES / 2,
            "{label}: too few frames encoded ({})",
            res.frames_encoded
        );
        // VideoTrackSource uses AdaptedVideoTrackSource(4), which aligns widths/heights down to multiples of 4.
        assert_bt601_quadrants_and_padding(label, &res.last_picture, tw & !3, th & !3);
        results.push(res);
    }

    // Report exact CPU & encode-time speedups.
    eprintln!(
        "1080p CPU reduction (LINEAR):      {:.2} -> {:.2} ms/f ({:.2}x lower process CPU), encode {:.2} -> {:.2} ms/f",
        results[0].cpu_ms_per_frame,
        results[1].cpu_ms_per_frame,
        results[0].cpu_ms_per_frame / results[1].cpu_ms_per_frame.max(0.001),
        results[0].total_encode_time_s * 1000.0 / f64::from(results[0].frames_encoded),
        results[1].total_encode_time_s * 1000.0 / f64::from(results[1].frames_encoded),
    );
    eprintln!(
        "1080p CPU reduction (4_TILED):     {:.2} -> {:.2} ms/f ({:.2}x lower process CPU), encode {:.2} -> {:.2} ms/f",
        results[0].cpu_ms_per_frame,
        results[2].cpu_ms_per_frame,
        results[0].cpu_ms_per_frame / results[2].cpu_ms_per_frame.max(0.001),
        results[0].total_encode_time_s * 1000.0 / f64::from(results[0].frames_encoded),
        results[2].total_encode_time_s * 1000.0 / f64::from(results[2].frames_encoded),
    );
    eprintln!(
        "1440p->1080p CPU reduction (4_TILED): {:.2} -> {:.2} ms/f ({:.2}x lower process CPU), encode {:.2} -> {:.2} ms/f",
        results[3].cpu_ms_per_frame,
        results[4].cpu_ms_per_frame,
        results[3].cpu_ms_per_frame / results[4].cpu_ms_per_frame.max(0.001),
        results[3].total_encode_time_s * 1000.0 / f64::from(results[3].frames_encoded),
        results[4].total_encode_time_s * 1000.0 / f64::from(results[4].frames_encoded),
    );
}
