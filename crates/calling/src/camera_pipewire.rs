//! Cross-platform PipeWire camera helpers: device deduplication against V4L2,
//! format ranking, and raw frame conversion into `I420Buffer`.
//!
//! The Linux portal + `libpipewire-0.3.so.0` backend lives in
//! `camera_pipewire_linux.rs`. Keeping the pure logic here ensures macOS and
//! Windows CI run all of its unit tests too.

use std::collections::HashSet;

#[cfg(any(target_os = "linux", test))]
use libwebrtc::native::yuv_helper::{abgr_to_i420, argb_to_i420, nv12_to_i420, yuy2_to_i420};
#[cfg(any(target_os = "linux", test))]
use libwebrtc::video_frame::I420Buffer;

use crate::camera::CameraDevice;
#[cfg(any(target_os = "linux", test))]
use crate::camera::i420_from_mjpeg;

pub(crate) const PIPEWIRE_KEY_PREFIX: &str = "pipewire:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PipeWireDeviceInfo {
    pub node_id: u32,
    pub node_name: String,
    pub friendly_name: String,
    pub device_api: Option<String>,
    pub v4l2_path: Option<String>,
}

impl PipeWireDeviceInfo {
    pub(crate) fn key(&self) -> String {
        let id = if self.node_name.trim().is_empty() {
            self.node_id.to_string()
        } else {
            self.node_name.trim().to_owned()
        };
        format!("{PIPEWIRE_KEY_PREFIX}{id}")
    }

    pub(crate) fn to_camera_device(&self) -> CameraDevice {
        CameraDevice {
            key: self.key(),
            name: self.friendly_name.clone(),
            dshow_alias: None,
        }
    }
}

pub(crate) fn is_pipewire_key(key: &str) -> bool {
    key.as_bytes()
        .get(..PIPEWIRE_KEY_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PIPEWIRE_KEY_PREFIX.as_bytes()))
}

pub(crate) fn strip_pipewire_key_prefix(key: &str) -> Option<&str> {
    is_pipewire_key(key).then(|| &key[PIPEWIRE_KEY_PREFIX.len()..])
}

fn normalize_v4l2_path(path: &str) -> Option<&str> {
    let trimmed = path.trim();
    let without_scheme =
        if trimmed.len() >= 5 && trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"v4l2:") {
            trimmed[5..].trim()
        } else {
            trimmed
        };
    (!without_scheme.is_empty()).then_some(without_scheme)
}

fn v4l2_node_index_from_path(path: &str) -> Option<&str> {
    let normalized = normalize_v4l2_path(path)?;
    let tail = normalized
        .strip_prefix("/dev/video")
        .or_else(|| normalized.strip_prefix("video"))?;
    (!tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())).then_some(tail)
}

/// WirePlumber appends ` (V4L2)` to V4L2-backed PipeWire node descriptions (e.g.
/// `Intel MIPI Camera (V4L2)`). Strip that suffix before matching against direct V4L2
/// entries or formatting the ` (PipeWire)` label.
fn strip_v4l2_suffix(name: &str) -> &str {
    let trimmed = name.trim();
    const SUFFIX: &[u8] = b"(v4l2)";
    let bytes = trimmed.as_bytes();
    if bytes.len() > SUFFIX.len()
        && bytes[bytes.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
    {
        let stripped = trimmed[..bytes.len() - SUFFIX.len()].trim_end();
        if !stripped.is_empty() {
            return stripped;
        }
    }
    trimmed
}

fn ends_with_pipewire_suffix(name: &str) -> bool {
    const SUFFIX: &[u8] = b"(pipewire)";
    let bytes = name.trim_end().as_bytes();
    bytes.len() >= SUFFIX.len() && bytes[bytes.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
}

fn names_match_v4l2(v4l2_name: &str, pw_base_name: &str) -> bool {
    let v4l2 = v4l2_name.trim();
    let pw = pw_base_name.trim();
    if v4l2.is_empty() || pw.is_empty() {
        return false;
    }
    if v4l2.eq_ignore_ascii_case(pw) {
        return true;
    }
    // UVC V4L2 card names often repeat the product name after `: `
    // (e.g. "UGREEN Camera 4K: UGREEN Camera" vs PipeWire "UGREEN Camera 4K").
    v4l2.len() > pw.len() + 2
        && v4l2.is_char_boundary(pw.len())
        && v4l2[..pw.len()].eq_ignore_ascii_case(pw)
        && v4l2[pw.len()..].starts_with(": ")
}

fn matches_v4l2_camera(v4l2_cameras: &[CameraDevice], candidate: &PipeWireDeviceInfo) -> bool {
    if let Some(normalized) = candidate.v4l2_path.as_deref().and_then(normalize_v4l2_path) {
        let candidate_index = v4l2_node_index_from_path(normalized);
        if v4l2_cameras.iter().any(|camera| {
            let key = camera.key.trim();
            key == normalized
                || candidate_index.is_some_and(|idx| key == idx || key == format!("video{idx}"))
        }) {
            return true;
        }
    }

    if candidate
        .device_api
        .as_deref()
        .is_some_and(|api| api.eq_ignore_ascii_case("v4l2"))
    {
        let base_name = strip_v4l2_suffix(&candidate.friendly_name);
        if v4l2_cameras
            .iter()
            .any(|camera| names_match_v4l2(&camera.name, base_name))
        {
            return true;
        }
    }

    false
}

/// Keeps all valid PipeWire cameras alongside V4L2 cameras, deduplicating
/// repeated PipeWire keys and labeling matching or V4L2-backed PipeWire nodes
/// with ` (PipeWire)` (replacing WirePlumber's misleading ` (V4L2)` suffix).
pub(crate) fn unique_pipewire_devices(
    v4l2_cameras: &[CameraDevice],
    pw_devices: Vec<PipeWireDeviceInfo>,
) -> Vec<PipeWireDeviceInfo> {
    let mut seen_keys = HashSet::new();
    let mut unique = Vec::new();
    for mut device in pw_devices {
        let trimmed = device.friendly_name.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !seen_keys.insert(device.key()) {
            continue;
        }
        let base_name = strip_v4l2_suffix(trimmed);
        let had_v4l2_suffix = base_name.len() != trimmed.len();
        let same_name = v4l2_cameras
            .iter()
            .any(|camera| names_match_v4l2(&camera.name, base_name));
        if matches_v4l2_camera(v4l2_cameras, &device) || same_name || had_v4l2_suffix {
            if ends_with_pipewire_suffix(base_name) {
                device.friendly_name = base_name.to_owned();
            } else {
                device.friendly_name = format!("{base_name} (PipeWire)");
            }
        }
        unique.push(device);
    }
    unique
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum PipeWirePixelFormat {
    Nv12 = 1,
    I420 = 2,
    Yuy2 = 3,
    Bgra = 4,
    Rgba = 5,
    Mjpeg = 6,
}

#[cfg(any(target_os = "linux", test))]
impl PipeWirePixelFormat {
    pub(crate) fn from_code(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Nv12),
            2 => Some(Self::I420),
            3 => Some(Self::Yuy2),
            4 => Some(Self::Bgra),
            5 => Some(Self::Rgba),
            6 => Some(Self::Mjpeg),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Nv12 => "NV12",
            Self::I420 => "I420",
            Self::Yuy2 => "YUY2",
            Self::Bgra => "BGRA",
            Self::Rgba => "RGBA",
            Self::Mjpeg => "MJPEG",
        }
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) struct PipeWireFrame {
    pub format: PipeWirePixelFormat,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub data: Vec<u8>,
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn format_label(
    width: u32,
    height: u32,
    fps: u32,
    format: PipeWirePixelFormat,
) -> String {
    format!("{width}x{height}@{fps} ({})", format.label())
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn pipewire_frame_to_i420(
    frame: &PipeWireFrame,
    rgba_scratch: &mut Vec<u8>,
) -> Option<I420Buffer> {
    let (width, height) = (frame.width, frame.height);
    if width < 2 || height < 2 || width % 2 != 0 || height % 2 != 0 {
        return None;
    }
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    let width_usize = width as usize;
    let height_usize = height as usize;

    match frame.format {
        PipeWirePixelFormat::Mjpeg => {
            let (buffer, decoded_w, decoded_h) = i420_from_mjpeg(&frame.data, rgba_scratch)?;
            (decoded_w == width && decoded_h == height).then_some(buffer)
        }
        PipeWirePixelFormat::I420 => {
            let y_stride = frame.stride.max(width) as usize;
            let uv_stride = (y_stride / 2).max(width_usize / 2);
            let y_size = y_stride.checked_mul(height_usize)?;
            let uv_size = uv_stride.checked_mul(height_usize / 2)?;
            let needed = y_size.checked_add(uv_size.checked_mul(2)?)?;
            if frame.data.len() < needed {
                return None;
            }
            let mut out = I420Buffer::new(width, height);
            let (dst_y_stride, dst_u_stride, dst_v_stride) = out.strides();
            let (dst_y, dst_u, dst_v) = out.data_mut();
            for row in 0..height_usize {
                let src = &frame.data[row * y_stride..row * y_stride + width_usize];
                let dst = &mut dst_y
                    [row * dst_y_stride as usize..row * dst_y_stride as usize + width_usize];
                dst.copy_from_slice(src);
            }
            let u_offset = y_size;
            let v_offset = y_size + uv_size;
            for row in 0..(height_usize / 2) {
                let u_src = &frame.data
                    [u_offset + row * uv_stride..u_offset + row * uv_stride + width_usize / 2];
                let u_dst = &mut dst_u
                    [row * dst_u_stride as usize..row * dst_u_stride as usize + width_usize / 2];
                u_dst.copy_from_slice(u_src);

                let v_src = &frame.data
                    [v_offset + row * uv_stride..v_offset + row * uv_stride + width_usize / 2];
                let v_dst = &mut dst_v
                    [row * dst_v_stride as usize..row * dst_v_stride as usize + width_usize / 2];
                v_dst.copy_from_slice(v_src);
            }
            Some(out)
        }
        PipeWirePixelFormat::Nv12 => {
            let y_stride = frame.stride.max(width) as usize;
            let y_stride_u32 = u32::try_from(y_stride).ok()?;
            let y_size = y_stride.checked_mul(height_usize)?;
            let uv_size = y_stride.checked_mul(height_usize / 2)?;
            if frame.data.len() < y_size.checked_add(uv_size)? {
                return None;
            }
            let mut out = I420Buffer::new(width, height);
            let (dst_y_stride, dst_u_stride, dst_v_stride) = out.strides();
            let (dst_y, dst_u, dst_v) = out.data_mut();
            nv12_to_i420(
                &frame.data[..y_size],
                y_stride_u32,
                &frame.data[y_size..y_size + uv_size],
                y_stride_u32,
                dst_y,
                dst_y_stride,
                dst_u,
                dst_u_stride,
                dst_v,
                dst_v_stride,
                w,
                h,
            );
            Some(out)
        }
        PipeWirePixelFormat::Yuy2 => {
            let row_bytes = width_usize.checked_mul(2)?;
            let src_stride = (frame.stride as usize).max(row_bytes);
            let src_stride_u32 = u32::try_from(src_stride).ok()?;
            if frame.data.len() < src_stride.checked_mul(height_usize)? {
                return None;
            }
            let mut out = I420Buffer::new(width, height);
            let (dst_y_stride, dst_u_stride, dst_v_stride) = out.strides();
            let (dst_y, dst_u, dst_v) = out.data_mut();
            yuy2_to_i420(
                &frame.data,
                src_stride_u32,
                dst_y,
                dst_y_stride,
                dst_u,
                dst_u_stride,
                dst_v,
                dst_v_stride,
                w,
                h,
            );
            Some(out)
        }
        PipeWirePixelFormat::Bgra | PipeWirePixelFormat::Rgba => {
            let row_bytes = width_usize.checked_mul(4)?;
            let src_stride = (frame.stride as usize).max(row_bytes);
            let src_stride_u32 = u32::try_from(src_stride).ok()?;
            if frame.data.len() < src_stride.checked_mul(height_usize)? {
                return None;
            }
            let mut out = I420Buffer::new(width, height);
            let (dst_y_stride, dst_u_stride, dst_v_stride) = out.strides();
            let (dst_y, dst_u, dst_v) = out.data_mut();
            let convert = if frame.format == PipeWirePixelFormat::Bgra {
                argb_to_i420
            } else {
                abgr_to_i420
            };
            convert(
                &frame.data,
                src_stride_u32,
                dst_y,
                dst_y_stride,
                dst_u,
                dst_u_stride,
                dst_v,
                dst_v_stride,
                w,
                h,
            );
            Some(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use libwebrtc::video_frame::VideoBuffer as _;

    use super::*;

    fn v4l2_cam(key: &str, name: &str) -> CameraDevice {
        CameraDevice {
            key: key.to_owned(),
            name: name.to_owned(),
            dshow_alias: None,
        }
    }

    fn pw_cam(
        node_id: u32,
        node_name: &str,
        friendly_name: &str,
        device_api: Option<&str>,
        v4l2_path: Option<&str>,
    ) -> PipeWireDeviceInfo {
        PipeWireDeviceInfo {
            node_id,
            node_name: node_name.to_owned(),
            friendly_name: friendly_name.to_owned(),
            device_api: device_api.map(str::to_owned),
            v4l2_path: v4l2_path.map(str::to_owned),
        }
    }

    #[test]
    fn key_prefix_and_strip_work() {
        let dev = pw_cam(
            42,
            "libcamera_input._pci-0000_00_14.0",
            "Built-in Front Camera",
            Some("libcamera"),
            None,
        );
        assert_eq!(dev.key(), "pipewire:libcamera_input._pci-0000_00_14.0");
        assert!(is_pipewire_key(&dev.key()));
        assert_eq!(
            strip_pipewire_key_prefix(&dev.key()),
            Some("libcamera_input._pci-0000_00_14.0")
        );
        assert!(!is_pipewire_key("0"));
        assert_eq!(strip_pipewire_key_prefix("0"), None);
    }

    #[test]
    fn unique_pipewire_devices_keeps_both_v4l2_and_libcamera_with_label_disambiguation() {
        let v4l2 = vec![v4l2_cam("0", "Logitech BRIO")];
        let pw = vec![
            pw_cam(
                10,
                "v4l2_input.pci-0000_00_14.0-usb-0_1_1.0",
                "Logitech BRIO",
                Some("v4l2"),
                Some("/dev/video0"),
            ),
            pw_cam(
                11,
                "libcamera_input._SB_.PC00.XHCI.RHUB.HS01",
                "Built-in Front Camera",
                Some("libcamera"),
                None,
            ),
            // Duplicate node_name should only appear once.
            pw_cam(
                12,
                "libcamera_input._SB_.PC00.XHCI.RHUB.HS01",
                "Built-in Front Camera",
                Some("libcamera"),
                None,
            ),
        ];

        let unique = unique_pipewire_devices(&v4l2, pw);
        assert_eq!(unique.len(), 2);
        assert_eq!(unique[0].node_id, 10);
        assert_eq!(unique[0].friendly_name, "Logitech BRIO (PipeWire)");
        assert_eq!(unique[1].node_id, 11);
        assert_eq!(unique[1].friendly_name, "Built-in Front Camera");
    }

    #[test]
    fn unique_pipewire_devices_disambiguates_v4l2_by_name_when_path_is_absent() {
        let v4l2 = vec![v4l2_cam("2", "USB Camera")];
        let pw = vec![pw_cam(
            20,
            "v4l2_input.usb",
            "USB Camera",
            Some("v4l2"),
            None,
        )];

        let unique = unique_pipewire_devices(&v4l2, pw);
        assert_eq!(unique.len(), 1);
        assert_eq!(unique[0].friendly_name, "USB Camera (PipeWire)");
    }

    #[test]
    fn unique_pipewire_devices_replaces_wireplumber_v4l2_suffix_with_pipewire() {
        let v4l2 = vec![
            v4l2_cam("/dev/video48", "UGREEN Camera 4K: UGREEN Camera"),
            v4l2_cam("/dev/video60", "Intel MIPI Camera"),
        ];
        let pw = vec![
            pw_cam(
                65,
                "v4l2_input.pci-0000_00_14.0-usb-0_1.2_1.0",
                "UGREEN Camera 4K (V4L2)",
                Some("v4l2"),
                Some("v4l2:/dev/video48"),
            ),
            pw_cam(
                63,
                "v4l2_input._sys_devices_virtual_video4linux_video60",
                "Intel MIPI Camera (V4L2)",
                None,
                None,
            ),
            pw_cam(
                70,
                "libcamera_input._SB_.PC00",
                "Built-in Front Camera",
                Some("libcamera"),
                None,
            ),
        ];

        let unique = unique_pipewire_devices(&v4l2, pw);
        assert_eq!(unique.len(), 3);
        assert_eq!(unique[0].friendly_name, "UGREEN Camera 4K (PipeWire)");
        assert_eq!(unique[1].friendly_name, "Intel MIPI Camera (PipeWire)");
        assert_eq!(unique[2].friendly_name, "Built-in Front Camera");
    }

    #[test]
    fn a_v4l2_camera_is_found_by_path_alone_and_by_uvc_name_alone() {
        let by_path = unique_pipewire_devices(
            &[v4l2_cam("/dev/video48", "Desk Camera")],
            vec![pw_cam(
                1,
                "a",
                "Other Name",
                None,
                Some("v4l2:/dev/video48"),
            )],
        );
        assert_eq!(by_path[0].friendly_name, "Other Name (PipeWire)");

        let by_name = unique_pipewire_devices(
            &[v4l2_cam("/dev/video48", "UGREEN Camera 4K: UGREEN Camera")],
            vec![pw_cam(2, "b", "UGREEN Camera 4K", None, None)],
        );
        assert_eq!(by_name[0].friendly_name, "UGREEN Camera 4K (PipeWire)");
    }

    #[test]
    fn strip_v4l2_suffix_and_paths_handle_utf8_and_edge_cases() {
        // Multi-byte UTF-8 characters straddling len - 6 must never panic.
        assert_eq!(strip_v4l2_suffix("USB – Cam"), "USB – Cam");
        assert_eq!(strip_v4l2_suffix("📷📷"), "📷📷");
        assert_eq!(strip_v4l2_suffix("Caméra (v4l2)"), "Caméra");
        assert_eq!(strip_v4l2_suffix("(V4L2)"), "(V4L2)");

        assert_eq!(v4l2_node_index_from_path("v4l2:/dev/video48"), Some("48"));
        assert_eq!(v4l2_node_index_from_path("V4L2:/dev/video60"), Some("60"));
        assert_eq!(v4l2_node_index_from_path("v4l2:"), None);

        let v4l2 = vec![v4l2_cam("/dev/video0", "USB – Cam")];
        let pw = vec![
            pw_cam(1, "node.utf8", "USB – Cam", Some("v4l2"), None),
            pw_cam(2, "node.already", "Desk Cam (PipeWire) (V4L2)", None, None),
        ];
        let unique = unique_pipewire_devices(&v4l2, pw);
        assert_eq!(unique[0].friendly_name, "USB – Cam (PipeWire)");
        assert_eq!(unique[1].friendly_name, "Desk Cam (PipeWire)");
    }

    #[test]
    fn pipewire_frame_to_i420_converts_nv12_and_i420() {
        let mut scratch = Vec::new();
        let nv12 = PipeWireFrame {
            format: PipeWirePixelFormat::Nv12,
            width: 4,
            height: 2,
            stride: 4,
            data: vec![
                16, 16, 16, 16, 16, 16, 16, 16, // Y (4x2)
                128, 128, 128, 128, // UV (4x1)
            ],
        };
        let out = pipewire_frame_to_i420(&nv12, &mut scratch).expect("nv12 converts");
        assert_eq!((out.width(), out.height()), (4, 2));

        let i420 = PipeWireFrame {
            format: PipeWirePixelFormat::I420,
            width: 4,
            height: 2,
            stride: 4,
            data: vec![
                200, 200, 200, 200, 200, 200, 200, 200, // Y
                128, 128, // U
                128, 128, // V
            ],
        };
        let out = pipewire_frame_to_i420(&i420, &mut scratch).expect("i420 converts");
        assert_eq!((out.width(), out.height()), (4, 2));
        assert_eq!(out.data().0[0], 200);
    }

    #[test]
    fn pipewire_frame_to_i420_converts_yuy2_and_bgra() {
        let mut scratch = Vec::new();
        let yuy2 = PipeWireFrame {
            format: PipeWirePixelFormat::Yuy2,
            width: 4,
            height: 2,
            stride: 8,
            data: vec![128; 16],
        };
        let out = pipewire_frame_to_i420(&yuy2, &mut scratch).expect("yuy2 converts");
        assert_eq!((out.width(), out.height()), (4, 2));

        let bgra = PipeWireFrame {
            format: PipeWirePixelFormat::Bgra,
            width: 2,
            height: 2,
            stride: 8,
            data: vec![255; 16],
        };
        let out = pipewire_frame_to_i420(&bgra, &mut scratch).expect("bgra converts");
        assert_eq!((out.width(), out.height()), (2, 2));

        let rgba = PipeWireFrame {
            format: PipeWirePixelFormat::Rgba,
            width: 2,
            height: 2,
            stride: 12,
            data: vec![128; 24],
        };
        let out =
            pipewire_frame_to_i420(&rgba, &mut scratch).expect("rgba converts with padded stride");
        assert_eq!((out.width(), out.height()), (2, 2));
    }

    #[test]
    fn key_falls_back_to_node_id_and_rejects_invalid_frames() {
        let dev = pw_cam(99, "   ", "Front Camera", None, None);
        assert_eq!(dev.key(), "pipewire:99");

        let mut scratch = Vec::new();
        let odd = PipeWireFrame {
            format: PipeWirePixelFormat::Nv12,
            width: 3,
            height: 2,
            stride: 3,
            data: vec![0; 12],
        };
        assert!(pipewire_frame_to_i420(&odd, &mut scratch).is_none());

        let truncated = PipeWireFrame {
            format: PipeWirePixelFormat::Nv12,
            width: 4,
            height: 2,
            stride: 4,
            data: vec![0; 4],
        };
        assert!(pipewire_frame_to_i420(&truncated, &mut scratch).is_none());

        let bad_mjpeg = PipeWireFrame {
            format: PipeWirePixelFormat::Mjpeg,
            width: 4,
            height: 2,
            stride: 0,
            data: vec![0x00, 0x01, 0x02],
        };
        assert!(pipewire_frame_to_i420(&bad_mjpeg, &mut scratch).is_none());
    }
}
