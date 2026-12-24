//! Cross-platform DirectShow camera helpers: device deduplication against Media
//! Foundation, format ranking, and raw frame conversion into `I420Buffer`.
//!
//! The Windows COM backend lives in `camera_dshow_windows.rs`. Keeping the pure
//! logic here ensures Linux and macOS CI run all of its unit tests too.

#[cfg(any(windows, test))]
use std::collections::BTreeMap;

#[cfg(any(windows, test))]
use libwebrtc::native::yuv_helper::{argb_to_i420, nv12_to_i420, yuy2_to_i420};
#[cfg(any(windows, test))]
use libwebrtc::video_frame::I420Buffer;

use crate::camera::CameraDevice;
#[cfg(any(windows, test))]
use crate::camera::{CAPTURE_FPS, i420_from_mjpeg, is_widescreen};
#[cfg(any(windows, test))]
use crate::video_quality::VideoQuality;

pub(crate) const DSHOW_KEY_PREFIX: &str = "dshow:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DShowDeviceInfo {
    pub display_name: String,
    pub friendly_name: String,
    pub device_path: Option<String>,
}

impl DShowDeviceInfo {
    pub(crate) fn key(&self) -> String {
        format!("{DSHOW_KEY_PREFIX}{}", self.display_name)
    }

    pub(crate) fn to_camera_device(&self) -> CameraDevice {
        CameraDevice {
            key: self.key(),
            name: self.friendly_name.clone(),
            dshow_alias: None,
        }
    }
}

/// OBS Studio's legacy DirectShow virtual camera filter CLSID. OBS v30+ also
/// registers a Media Foundation virtual camera with the same friendly name, so
/// this specific pair is known to refer to the same virtual camera.
const OBS_VIRTUAL_CAM_DSHOW_CLSID: &str = "{A3FCE0F5-3493-419F-958A-ABA1250EC20B}";
const VIDEO_INPUT_CATEGORY_CLSID: &str = "{860BB310-5D01-11D0-BD3B-00A0C911CE86}";

pub(crate) fn is_dshow_key(key: &str) -> bool {
    key.as_bytes()
        .get(..DSHOW_KEY_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(DSHOW_KEY_PREFIX.as_bytes()))
}

pub(crate) fn strip_dshow_key_prefix(key: &str) -> Option<&str> {
    is_dshow_key(key).then(|| &key[DSHOW_KEY_PREFIX.len()..])
}

/// Extracts the DirectShow filter CLSID (`{...}`) from a software moniker
/// display name such as `@device:sw:{860BB310-...}\{clsid}` or a bare `{clsid}`.
fn dshow_filter_clsid(display_name: &str) -> Option<&str> {
    let trimmed = display_name.trim();
    let start = trimmed.rfind('{')?;
    let end = trimmed[start..].find('}')?;
    let guid = &trimmed[start..=start + end];
    if guid.len() != 38 || guid.eq_ignore_ascii_case(VIDEO_INPUT_CATEGORY_CLSID) {
        return None;
    }
    Some(guid)
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Strips the trailing `#{guid}...` device interface suffix so a Media Foundation
/// symbolic link (`KSCATEGORY_VIDEO_CAMERA`) matches its DirectShow `DevicePath`
/// (`KSCATEGORY_VIDEO`) for the same physical or WDM camera.
pub(crate) fn without_interface_guid(path: &str) -> &str {
    let trimmed = path.trim();
    match trimmed.rfind("#{") {
        Some(index) => {
            let suffix = &trimmed[index + 2..];
            if let Some(close) = suffix.find('}') {
                let tail = &suffix[close + 1..];
                if !tail.contains('#') {
                    return &trimmed[..index];
                }
            }
            trimmed
        }
        None => trimmed,
    }
}

pub(crate) fn matching_media_foundation_camera<'a>(
    media_foundation_cameras: &'a [CameraDevice],
    candidate: &DShowDeviceInfo,
) -> Option<&'a CameraDevice> {
    if let Some(device_path) = candidate
        .device_path
        .as_deref()
        .map(without_interface_guid)
        .filter(|path| !path.is_empty())
    {
        if let Some(found) = media_foundation_cameras.iter().find(|camera| {
            let media_foundation_path = without_interface_guid(&camera.key);
            !media_foundation_path.is_empty()
                && media_foundation_path.eq_ignore_ascii_case(device_path)
        }) {
            return Some(found);
        }
    }
    // Pathless DirectShow virtual cameras are deduplicated only when a
    // corroborating filter CLSID matches a Media Foundation symbolic link or a
    // known dual-registration mapping confirms they are the same camera.
    let clsid = dshow_filter_clsid(&candidate.display_name)?;
    if let Some(found) = media_foundation_cameras
        .iter()
        .find(|camera| contains_ascii_case_insensitive(&camera.key, clsid))
    {
        return Some(found);
    }
    if clsid.eq_ignore_ascii_case(OBS_VIRTUAL_CAM_DSHOW_CLSID) {
        return media_foundation_cameras.iter().find(|camera| {
            camera
                .name
                .trim()
                .eq_ignore_ascii_case("OBS Virtual Camera")
        });
    }
    None
}

/// Notes on each Media Foundation camera the DirectShow key of the same camera, so a choice saved
/// with that key still finds it.
pub(crate) fn note_dshow_aliases(cameras: &mut [CameraDevice], dshow_devices: &[DShowDeviceInfo]) {
    for device in dshow_devices {
        let Some(key) =
            matching_media_foundation_camera(cameras, device).map(|camera| camera.key.clone())
        else {
            continue;
        };
        if let Some(camera) = cameras.iter_mut().find(|camera| camera.key == key) {
            camera.dshow_alias = Some(device.key());
        }
    }
}

/// Filters DirectShow devices down to those not already exposed by Media
/// Foundation, rejecting ambiguous entries that share a duplicate `display_name`.
pub(crate) fn unique_dshow_devices(
    media_foundation_cameras: &[CameraDevice],
    dshow_devices: Vec<DShowDeviceInfo>,
) -> Vec<DShowDeviceInfo> {
    let mut display_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for device in &dshow_devices {
        let display = device.display_name.trim();
        if !display.is_empty() {
            *display_counts
                .entry(display.to_ascii_lowercase())
                .or_insert(0) += 1;
        }
    }
    let mut kept = Vec::new();
    for device in dshow_devices {
        let display = device.display_name.trim();
        if device.friendly_name.trim().is_empty() || display.is_empty() {
            continue;
        }
        if display_counts
            .get(&display.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
            > 1
        {
            continue;
        }
        if matching_media_foundation_camera(media_foundation_cameras, &device).is_some() {
            continue;
        }
        kept.push(device);
    }
    kept
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DShowPixelFormat {
    I420,
    Nv12,
    Yuy2,
    Rgb32,
    Argb32,
    Rgb24,
    Mjpeg,
}

#[cfg(any(windows, test))]
impl DShowPixelFormat {
    pub(crate) fn short_name(self) -> &'static str {
        match self {
            Self::I420 => "I420",
            Self::Nv12 => "NV12",
            Self::Yuy2 => "YUY2",
            Self::Rgb32 => "RGB32",
            Self::Argb32 => "ARGB32",
            Self::Rgb24 => "RGB24",
            Self::Mjpeg => "MJPG",
        }
    }

    pub(crate) fn rank(self) -> u8 {
        match self {
            Self::I420 => 6,
            Self::Nv12 => 5,
            Self::Yuy2 => 4,
            Self::Rgb32 => 3,
            Self::Argb32 => 3,
            Self::Rgb24 => 2,
            Self::Mjpeg => 1,
        }
    }

    pub(crate) fn is_bottom_up(self, bi_height: i32) -> bool {
        matches!(self, Self::Rgb32 | Self::Argb32 | Self::Rgb24) && bi_height > 0
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DShowVideoFormat {
    pub pixel_format: DShowPixelFormat,
    pub width: u32,
    pub height: u32,
    /// Pixel stride of the source buffer (`bmiHeader.biWidth.unsigned_abs()`),
    /// which may exceed visible `width` when DirectShow sets `rcTarget`.
    pub stride_pixels: u32,
    /// Full allocated height of the source buffer (`bmiHeader.biHeight.unsigned_abs()`),
    /// which may exceed visible `height` when DirectShow sets `rcTarget` vertically.
    pub buffer_height: u32,
    pub frame_rate: u32,
    pub bottom_up: bool,
}

#[cfg(any(windows, test))]
impl DShowVideoFormat {
    pub(crate) fn label(&self) -> String {
        format!(
            "{} {}x{} @{}",
            self.pixel_format.short_name(),
            self.width,
            self.height,
            self.frame_rate
        )
    }

    pub(crate) fn is_valid_size(&self) -> bool {
        let planar_even = !matches!(
            self.pixel_format,
            DShowPixelFormat::I420 | DShowPixelFormat::Nv12
        ) || (self.stride_pixels % 2 == 0 && self.buffer_height % 2 == 0);
        self.width >= 2
            && self.height >= 2
            && self.width % 2 == 0
            && self.height % 2 == 0
            && self.stride_pixels >= self.width
            && self.buffer_height >= self.height
            && planar_even
    }

    fn effective_stride_pixels(&self) -> u32 {
        self.stride_pixels.max(self.width)
    }

    fn effective_buffer_height(&self) -> u32 {
        self.buffer_height.max(self.height)
    }
}

/// Validates a DirectShow `rcTarget` rectangle against the full DIB buffer size.
/// Accepts empty rectangles `(0, 0, 0, 0)` (full buffer) and zero-origin crops
/// `(0, 0, width, height)`; rejects nonzero origins and out-of-bounds rectangles.
#[cfg(any(windows, test))]
pub(crate) fn resolve_target_rect(
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    stride_pixels: u32,
    buffer_height: u32,
) -> Option<(u32, u32)> {
    if left == 0 && top == 0 && right == 0 && bottom == 0 {
        return Some((stride_pixels, buffer_height));
    }
    if left != 0 || top != 0 || right <= 0 || bottom <= 0 {
        return None;
    }
    let width = right as u32;
    let height = bottom as u32;
    (width <= stride_pixels && height <= buffer_height).then_some((width, height))
}

/// Converts a DirectShow `AvgTimePerFrame` (100-nanosecond units) into a rounded
/// frame rate. Zero means the source did not report a rate, treated as 30 fps.
#[cfg(any(windows, test))]
pub(crate) fn fps_from_avg_time(avg_time_per_frame: i64) -> u32 {
    if avg_time_per_frame <= 0 {
        return CAPTURE_FPS;
    }
    let units = avg_time_per_frame as u64;
    ((10_000_000 + units / 2) / units).max(1) as u32
}

#[cfg(any(windows, test))]
fn widescreen_tier(width: u32, height: u32, capture_height: u32) -> u8 {
    match (is_widescreen(width, height), height) {
        (true, height) if height == capture_height => 3,
        (true, height) if height > capture_height => 2,
        (true, _) => 1,
        (false, _) => 0,
    }
}

/// Ranks all valid format indices in descending preference order for `quality`:
/// >=30 fps within the capture height cap, then >=30 fps out of cap, then slower
/// modes within cap, then remaining valid modes.
#[cfg(any(windows, test))]
pub(crate) fn ranked_dshow_format_indices(
    formats: &[DShowVideoFormat],
    quality: VideoQuality,
) -> Vec<usize> {
    let capture_height = quality.capture_height();
    let largest = quality.largest_sensor_height();
    let in_bounds = |format: &DShowVideoFormat| {
        format.height <= capture_height
            || (is_widescreen(format.width, format.height) && format.height <= largest)
    };
    let rank_key = |format: &DShowVideoFormat| {
        let fast = format.frame_rate >= CAPTURE_FPS;
        let bounded = in_bounds(format);
        let tier: u8 = match (fast, bounded) {
            (true, true) => 3,
            (true, false) => 2,
            (false, true) => 1,
            (false, false) => 0,
        };
        // Fast modes prefer the lowest rate >=30 fps (30 over 60); slow modes
        // prefer the highest available rate.
        let slow_rate = if fast { 0 } else { format.frame_rate };
        (
            tier,
            slow_rate,
            widescreen_tier(format.width, format.height, capture_height),
            std::cmp::Reverse(format.height.abs_diff(capture_height)),
            format.pixel_format.rank(),
            std::cmp::Reverse(format.frame_rate),
            format.width,
        )
    };
    let mut indices: Vec<usize> = formats
        .iter()
        .enumerate()
        .filter(|(_, format)| format.is_valid_size())
        .map(|(index, _)| index)
        .collect();
    indices.sort_by(|&left, &right| rank_key(&formats[right]).cmp(&rank_key(&formats[left])));
    indices
}

/// Picks the best index from `formats` for `quality`.
#[cfg(test)]
pub(crate) fn pick_dshow_format_index(
    formats: &[DShowVideoFormat],
    quality: VideoQuality,
) -> Option<usize> {
    ranked_dshow_format_indices(formats, quality)
        .into_iter()
        .next()
}

#[cfg(any(windows, test))]
pub(crate) fn offered_dshow_label(formats: &[DShowVideoFormat]) -> String {
    let mut sizes = BTreeMap::new();
    for format in formats {
        if !format.is_valid_size() {
            continue;
        }
        let rate = sizes
            .entry((
                format.pixel_format.short_name(),
                std::cmp::Reverse((format.height, format.width)),
            ))
            .or_insert(0);
        *rate = format.frame_rate.max(*rate);
    }
    sizes
        .iter()
        .map(|((name, std::cmp::Reverse((height, width))), rate)| {
            format!("{name} {width}x{height} @{rate}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(any(windows, test))]
pub(crate) fn i420_from_planar(
    data: &[u8],
    width: u32,
    height: u32,
    stride_pixels: u32,
    buffer_height: u32,
) -> Option<I420Buffer> {
    let src_stride_y = stride_pixels.max(width) as usize;
    let src_height = buffer_height.max(height) as usize;
    if src_stride_y % 2 != 0 || src_height % 2 != 0 {
        return None;
    }
    let src_stride_uv = src_stride_y / 2;
    let src_chroma_height = src_height / 2;
    let luma_len = src_stride_y.checked_mul(src_height)?;
    let chroma_plane_len = src_stride_uv.checked_mul(src_chroma_height)?;
    let total = luma_len.checked_add(chroma_plane_len.checked_mul(2)?)?;
    if data.len() < total {
        return None;
    }
    let chroma_width = (width as usize) / 2;
    let chroma_height = (height as usize) / 2;
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (dst_y, dst_u, dst_v) = buffer.data_mut();
    let (src_y, rest) = data.split_at(luma_len);
    let (src_u, src_v) = rest.split_at(chroma_plane_len);
    for row in 0..height as usize {
        let dst_start = row * stride_y as usize;
        let src_start = row * src_stride_y;
        dst_y[dst_start..dst_start + width as usize]
            .copy_from_slice(&src_y[src_start..src_start + width as usize]);
    }
    for row in 0..chroma_height {
        let src_start = row * src_stride_uv;
        let dst_u_start = row * stride_u as usize;
        let dst_v_start = row * stride_v as usize;
        dst_u[dst_u_start..dst_u_start + chroma_width]
            .copy_from_slice(&src_u[src_start..src_start + chroma_width]);
        dst_v[dst_v_start..dst_v_start + chroma_width]
            .copy_from_slice(&src_v[src_start..src_start + chroma_width]);
    }
    Some(buffer)
}

#[cfg(any(windows, test))]
fn i420_from_nv12_strided(
    data: &[u8],
    width: u32,
    height: u32,
    stride_pixels: u32,
    buffer_height: u32,
) -> Option<I420Buffer> {
    let src_stride = stride_pixels.max(width);
    let src_height = buffer_height.max(height);
    if src_stride % 2 != 0 || src_height % 2 != 0 {
        return None;
    }
    let luma_len = (src_stride as usize).checked_mul(src_height as usize)?;
    let chroma_len = (src_stride as usize).checked_mul((src_height as usize) / 2)?;
    let total = luma_len.checked_add(chroma_len)?;
    if data.len() < total {
        return None;
    }
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    let (source_y, source_uv) = data.split_at(luma_len);
    let visible_y_len = (src_stride as usize).checked_mul(height as usize)?;
    let visible_uv_len = (src_stride as usize).checked_mul((height as usize) / 2)?;
    nv12_to_i420(
        &source_y[..visible_y_len],
        src_stride,
        &source_uv[..visible_uv_len],
        src_stride,
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        width as i32,
        height as i32,
    );
    Some(buffer)
}

#[cfg(any(windows, test))]
fn i420_from_yuy2_strided(
    data: &[u8],
    width: u32,
    height: u32,
    stride_pixels: u32,
    buffer_height: u32,
) -> Option<I420Buffer> {
    let row_bytes = stride_pixels.max(width).checked_mul(2)?;
    let total_required = (row_bytes as usize).checked_mul(buffer_height.max(height) as usize)?;
    let visible_required = (row_bytes as usize).checked_mul(height as usize)?;
    if data.len() < total_required {
        return None;
    }
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    yuy2_to_i420(
        &data[..visible_required],
        row_bytes,
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        width as i32,
        height as i32,
    );
    Some(buffer)
}

/// Converts Windows `RGB32`/`ARGB32` (memory order `[B, G, R, A/X]`, which matches
/// libyuv `ARGB`) into `I420Buffer`, handling bottom-up DIBs and padded strides
/// without an extra copy.
#[cfg(any(windows, test))]
pub(crate) fn i420_from_bgra(
    data: &[u8],
    width: u32,
    height: u32,
    stride_pixels: u32,
    buffer_height: u32,
    bottom_up: bool,
) -> Option<I420Buffer> {
    let row_bytes = stride_pixels.max(width).checked_mul(4)?;
    let src_height = buffer_height.max(height) as usize;
    let total_required = (row_bytes as usize).checked_mul(src_height)?;
    let visible_required = (row_bytes as usize).checked_mul(height as usize)?;
    if data.len() < total_required {
        return None;
    }
    // In a bottom-up DIB, row 0 of the visible picture sits at the top of memory
    // (index `src_height - 1`), so vertical padding lies at the bottom (low indices).
    let slice = if bottom_up {
        let start = (src_height - height as usize) * row_bytes as usize;
        &data[start..start + visible_required]
    } else {
        &data[..visible_required]
    };
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    let signed_height = if bottom_up {
        -(height as i32)
    } else {
        height as i32
    };
    argb_to_i420(
        slice,
        row_bytes,
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        width as i32,
        signed_height,
    );
    Some(buffer)
}

/// Converts Windows `RGB24` (memory order `[B, G, R]` with 4-byte-aligned DIB rows)
/// into `I420Buffer`.
#[cfg(any(windows, test))]
pub(crate) fn i420_from_bgr24(
    data: &[u8],
    width: u32,
    height: u32,
    stride_pixels: u32,
    buffer_height: u32,
    bottom_up: bool,
    bgra_scratch: &mut Vec<u8>,
) -> Option<I420Buffer> {
    let packed_row = (width as usize).checked_mul(3)?;
    let stride_row = (stride_pixels.max(width) as usize).checked_mul(3)?;
    let src_stride = (stride_row + 3) & !3;
    let src_height = buffer_height.max(height) as usize;
    let required = src_stride.checked_mul(src_height)?;
    if data.len() < required {
        return None;
    }
    let bgra_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    bgra_scratch.clear();
    bgra_scratch.reserve(bgra_len);
    for row in 0..height as usize {
        let src_row = if bottom_up { src_height - 1 - row } else { row };
        let row_slice = &data[src_row * src_stride..src_row * src_stride + packed_row];
        for pixel in row_slice.chunks_exact(3) {
            bgra_scratch.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
    }
    i420_from_bgra(bgra_scratch, width, height, width, height, false)
}

#[cfg(any(windows, test))]
pub(crate) fn dshow_frame_to_i420(
    format: DShowVideoFormat,
    data: &[u8],
    scratch: &mut Vec<u8>,
) -> Option<I420Buffer> {
    if !format.is_valid_size() {
        return None;
    }
    let stride_pixels = format.effective_stride_pixels();
    let buffer_height = format.effective_buffer_height();
    match format.pixel_format {
        DShowPixelFormat::I420 => i420_from_planar(
            data,
            format.width,
            format.height,
            stride_pixels,
            buffer_height,
        ),
        DShowPixelFormat::Nv12 => i420_from_nv12_strided(
            data,
            format.width,
            format.height,
            stride_pixels,
            buffer_height,
        ),
        DShowPixelFormat::Yuy2 => i420_from_yuy2_strided(
            data,
            format.width,
            format.height,
            stride_pixels,
            buffer_height,
        ),
        DShowPixelFormat::Rgb32 | DShowPixelFormat::Argb32 => i420_from_bgra(
            data,
            format.width,
            format.height,
            stride_pixels,
            buffer_height,
            format.bottom_up,
        ),
        DShowPixelFormat::Rgb24 => i420_from_bgr24(
            data,
            format.width,
            format.height,
            stride_pixels,
            buffer_height,
            format.bottom_up,
            scratch,
        ),
        DShowPixelFormat::Mjpeg => i420_from_mjpeg(data, scratch).map(|(buffer, _, _)| buffer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media_foundation_camera(key: &str, name: &str) -> CameraDevice {
        CameraDevice {
            key: key.to_owned(),
            name: name.to_owned(),
            dshow_alias: None,
        }
    }

    fn dshow_device(display: &str, name: &str, device_path: Option<&str>) -> DShowDeviceInfo {
        DShowDeviceInfo {
            display_name: display.to_owned(),
            friendly_name: name.to_owned(),
            device_path: device_path.map(str::to_owned),
        }
    }

    #[test]
    fn directshow_devices_matching_media_foundation_are_deduplicated_and_virtual_cameras_stay() {
        let media_foundation = vec![
            media_foundation_camera(
                r"\\?\usb#vid_0bda&pid_558f&mi_00#6&3b78f37&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
                "USB Video Device",
            ),
            media_foundation_camera(
                r"\\?\root#camera#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
                "Smart Connect Camera",
            ),
            media_foundation_camera(
                r"\\?\root#obs#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
                "OBS Virtual Camera",
            ),
            media_foundation_camera(
                r"\\?\swd#camera#{12345678-1234-1234-1234-123456789abc}#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
                "Shared Name Camera",
            ),
        ];
        let directshow = vec![
            dshow_device(
                "@device:pnp:usb",
                "USB Video Device",
                Some(
                    r"\\?\usb#vid_0bda&pid_558f&mi_00#6&3b78f37&0&0000#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\global",
                ),
            ),
            dshow_device(
                "@device:pnp:smart",
                "Smart Connect Camera",
                Some(r"\\?\root#camera#0000#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\global"),
            ),
            // OBS Virtual Camera known dual-registration CLSID matches MF OBS Virtual Camera.
            dshow_device(
                "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}",
                "OBS Virtual Camera",
                None,
            ),
            // Corroborating filter CLSID embedded in the MF symbolic link deduplicates too.
            dshow_device(
                "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{12345678-1234-1234-1234-123456789ABC}",
                "Shared Name Camera",
                None,
            ),
            // Distinct pathless camera sharing only a friendly name stays visible.
            dshow_device(
                "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{99999999-1111-2222-3333-444444444444}",
                "Shared Name Camera",
                None,
            ),
            // DirectShow-only virtual camera (no DevicePath, absent from MF).
            dshow_device(
                "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{7BBFF097-B3FB-4B26-B685-7A998DE7CEAC}",
                "Camera (NVIDIA Broadcast)",
                None,
            ),
            // Ambiguous entries sharing a duplicate display_name are both rejected.
            dshow_device("@device:sw:ambiguous", "Ambiguous A", None),
            dshow_device("@device:sw:ambiguous", "Ambiguous B", None),
        ];

        let kept = unique_dshow_devices(&media_foundation, directshow);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].friendly_name, "Shared Name Camera");
        assert_eq!(kept[1].friendly_name, "Camera (NVIDIA Broadcast)");
        assert!(is_dshow_key(&kept[1].key()));
    }

    #[test]
    fn is_dshow_key_handles_mixed_case_and_multibyte_utf8_without_panicking() {
        assert!(is_dshow_key("dshow:@device:sw:x"));
        assert!(is_dshow_key("DsHoW:@device:sw:x"));
        assert_eq!(strip_dshow_key_prefix("DSHOW:abc"), Some("abc"));
        // Byte offset 6 lands inside a multi-byte UTF-8 character in these strings.
        assert!(!is_dshow_key("Câmera Virtuäl"));
        assert!(!is_dshow_key("日本語カメラ"));
        assert!(!is_dshow_key("😀😀😀"));
        assert!(!is_dshow_key("dshow"));
    }

    #[test]
    fn is_valid_size_rejects_odd_planar_strides_and_preserves_packed_rgb_strides() {
        let make = |pixel_format, stride_pixels, buffer_height| DShowVideoFormat {
            pixel_format,
            width: 640,
            height: 360,
            stride_pixels,
            buffer_height,
            frame_rate: 30,
            bottom_up: false,
        };
        assert!(!make(DShowPixelFormat::Nv12, 641, 360).is_valid_size());
        assert!(!make(DShowPixelFormat::Nv12, 640, 361).is_valid_size());
        assert!(!make(DShowPixelFormat::I420, 641, 360).is_valid_size());
        assert!(make(DShowPixelFormat::Nv12, 642, 362).is_valid_size());
        assert!(make(DShowPixelFormat::Rgb32, 641, 360).is_valid_size());
        assert!(make(DShowPixelFormat::Rgb24, 641, 360).is_valid_size());
    }

    #[test]
    fn resolve_target_rect_accepts_empty_and_zero_origin_and_rejects_nonzero_offsets() {
        assert_eq!(
            resolve_target_rect(0, 0, 0, 0, 1280, 720),
            Some((1280, 720))
        );
        assert_eq!(
            resolve_target_rect(0, 0, 1280, 720, 1280, 736),
            Some((1280, 720))
        );
        assert_eq!(resolve_target_rect(16, 0, 1296, 720, 1312, 720), None);
        assert_eq!(resolve_target_rect(0, 8, 1280, 728, 1280, 736), None);
        assert_eq!(resolve_target_rect(0, 0, 1920, 1080, 1280, 720), None);
    }

    #[test]
    fn ranked_dshow_format_indices_orders_candidates_for_fallback_retries() {
        let format = |pixel_format, width, height, frame_rate| DShowVideoFormat {
            pixel_format,
            width,
            height,
            stride_pixels: width,
            buffer_height: height,
            frame_rate,
            bottom_up: true,
        };
        let formats = vec![
            format(DShowPixelFormat::Rgb24, 1280, 720, 30), // index 0: 2nd best
            format(DShowPixelFormat::Rgb32, 1280, 720, 30), // index 1: best
            format(DShowPixelFormat::Rgb32, 2560, 1440, 30), // index 2: fast out-of-bounds
            format(DShowPixelFormat::Rgb32, 1280, 720, 15), // index 3: slow in-bounds
        ];
        assert_eq!(
            ranked_dshow_format_indices(&formats, VideoQuality::Auto),
            vec![1, 0, 2, 3]
        );
    }

    #[test]
    fn without_interface_guid_strips_only_the_trailing_interface_suffix() {
        assert_eq!(
            without_interface_guid(
                r"\\?\root#{11111111-1111-1111-1111-111111111111}#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global"
            ),
            r"\\?\root#{11111111-1111-1111-1111-111111111111}#0000"
        );
        // An embedded class GUID with further `#` segments after it is preserved.
        assert_eq!(
            without_interface_guid(r"\\?\root#{11111111-1111-1111-1111-111111111111}#0000"),
            r"\\?\root#{11111111-1111-1111-1111-111111111111}#0000"
        );
        assert_ne!(
            without_interface_guid(r"\\?\root#{aaaa}#0000#{e532}\global"),
            without_interface_guid(r"\\?\root#{bbbb}#0000#{65e8}\global")
        );
    }

    #[test]
    fn picks_widescreen_target_resolution_and_prefers_rgb32_over_rgb24_for_virtual_cameras() {
        let format = |pixel_format, width, height, frame_rate| DShowVideoFormat {
            pixel_format,
            width,
            height,
            stride_pixels: width,
            buffer_height: height,
            frame_rate,
            bottom_up: true,
        };
        let formats = vec![
            format(DShowPixelFormat::Rgb32, 3840, 2160, 30),
            format(DShowPixelFormat::Rgb24, 1920, 1080, 30),
            format(DShowPixelFormat::Rgb32, 1920, 1080, 30),
            format(DShowPixelFormat::Rgb32, 1280, 960, 30),
            format(DShowPixelFormat::Rgb24, 1280, 720, 30),
            format(DShowPixelFormat::Rgb32, 1280, 720, 30),
            format(DShowPixelFormat::Rgb32, 640, 360, 30),
        ];

        let auto_index = pick_dshow_format_index(&formats, VideoQuality::Auto).unwrap();
        assert_eq!(formats[auto_index].width, 1280);
        assert_eq!(formats[auto_index].height, 720);
        assert_eq!(formats[auto_index].pixel_format, DShowPixelFormat::Rgb32);

        let p1080_index = pick_dshow_format_index(&formats, VideoQuality::P1080).unwrap();
        assert_eq!(formats[p1080_index].width, 1920);
        assert_eq!(formats[p1080_index].height, 1080);
        assert_eq!(formats[p1080_index].pixel_format, DShowPixelFormat::Rgb32);
    }

    #[test]
    fn large_only_camera_fallback_still_prefers_thirty_fps_over_slow_rates() {
        let format = |width, height, frame_rate| DShowVideoFormat {
            pixel_format: DShowPixelFormat::Rgb32,
            width,
            height,
            stride_pixels: width,
            buffer_height: height,
            frame_rate,
            bottom_up: true,
        };
        let formats = vec![
            format(640, 480, 5),
            format(2560, 1440, 5),
            format(2560, 1440, 15),
            format(2560, 1440, 30),
            format(3840, 2160, 60),
        ];
        // A 30 fps out-of-bounds mode beats a 5 fps in-bounds mode.
        let picked = pick_dshow_format_index(&formats, VideoQuality::Auto).unwrap();
        assert_eq!(formats[picked].width, 2560);
        assert_eq!(formats[picked].frame_rate, 30);

        let slow_only = vec![format(2560, 1440, 5), format(2560, 1440, 15)];
        let picked_slow = pick_dshow_format_index(&slow_only, VideoQuality::Auto).unwrap();
        assert_eq!(slow_only[picked_slow].frame_rate, 15);
    }

    #[test]
    fn avg_time_per_frame_rounds_ntsc_and_defaults_zero_to_capture_fps() {
        assert_eq!(fps_from_avg_time(333_333), 30);
        assert_eq!(fps_from_avg_time(333_667), 30);
        assert_eq!(fps_from_avg_time(166_667), 60);
        assert_eq!(fps_from_avg_time(0), CAPTURE_FPS);
        assert_eq!(fps_from_avg_time(-1), CAPTURE_FPS);
    }

    #[test]
    fn bgra_bottom_up_flips_rows_and_handles_padded_stride_and_vertical_crop() {
        // 4x4 visible bottom-up BGRA inside a 6x6 padded buffer (rows 0..2 are
        // bottom vertical padding; rows 2..4 are visible bottom = black; rows
        // 4..6 are visible top = white).
        let (width, height, stride_pixels, buffer_height) = (4u32, 4u32, 6u32, 6u32);
        let row_bytes = (stride_pixels * 4) as usize;
        let mut bgra = vec![0u8; row_bytes * buffer_height as usize];
        // Put grey in the bottom padding rows to prove they are skipped.
        bgra[..2 * row_bytes].fill(128);
        for row in 4..6 {
            for col in 0..width as usize {
                let offset = row * row_bytes + col * 4;
                bgra[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let flipped =
            i420_from_bgra(&bgra, width, height, stride_pixels, buffer_height, true).unwrap();
        let (stride_y, _, _) = flipped.strides();
        let (plane_y, _, _) = flipped.data();
        let top_luma = plane_y[0];
        let bottom_luma = plane_y[3 * stride_y as usize];
        assert!(top_luma > 200, "top row should be bright, got {top_luma}");
        assert!(
            bottom_luma < 40,
            "bottom visible row should be dark (padding skipped), got {bottom_luma}"
        );
    }

    #[test]
    fn bgr24_handles_padded_rows_and_bottom_up_orientation() {
        // Width 6 -> 6 * 3 = 18 bytes packed -> 20 bytes DIB stride (4-byte aligned).
        let (width, height) = (6u32, 4u32);
        let stride = 20usize;
        let mut bgr = vec![0u8; stride * height as usize];
        // Bottom-up: rows 2..4 in memory are the top half of the picture (white).
        for row in 2..4 {
            bgr[row * stride..row * stride + 18].fill(255);
        }
        let mut scratch = Vec::new();
        let i420 = i420_from_bgr24(&bgr, width, height, width, height, true, &mut scratch).unwrap();
        let (stride_y, _, _) = i420.strides();
        let (plane_y, _, _) = i420.data();
        assert!(plane_y[0] > 200);
        assert!(plane_y[3 * stride_y as usize] < 40);
    }

    #[test]
    fn offered_dshow_label_and_bottom_up_orientation_match_directshow_rules() {
        let format = |pixel_format, width, height, frame_rate| DShowVideoFormat {
            pixel_format,
            width,
            height,
            stride_pixels: width,
            buffer_height: height,
            frame_rate,
            bottom_up: pixel_format.is_bottom_up(height as i32),
        };
        let list = [
            format(DShowPixelFormat::Rgb32, 1280, 720, 30),
            format(DShowPixelFormat::Rgb32, 1280, 720, 15),
            format(DShowPixelFormat::Argb32, 1920, 1080, 30),
        ];
        assert_eq!(list[0].label(), "RGB32 1280x720 @30");
        assert_eq!(
            offered_dshow_label(&list),
            "ARGB32 1920x1080 @30, RGB32 1280x720 @30"
        );
        assert!(DShowPixelFormat::Rgb32.is_bottom_up(720));
        assert!(!DShowPixelFormat::Rgb32.is_bottom_up(-720));
        assert!(!DShowPixelFormat::Nv12.is_bottom_up(720));
    }

    #[test]
    fn dshow_frame_to_i420_dispatches_all_supported_pixel_formats() {
        let mut scratch = Vec::new();

        // Planar I420 4x2 visible inside a 4x4 vertically padded buffer:
        // 16 bytes Y (last 8 are vertical padding), 4 bytes U (last 2 padding), 4 bytes V.
        let mut planar = vec![0u8; 24];
        planar[..8].copy_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);
        planar[16..18].copy_from_slice(&[110, 120]);
        planar[20..22].copy_from_slice(&[210, 220]);
        let buffer = dshow_frame_to_i420(
            DShowVideoFormat {
                pixel_format: DShowPixelFormat::I420,
                width: 4,
                height: 2,
                stride_pixels: 4,
                buffer_height: 4,
                frame_rate: 30,
                bottom_up: false,
            },
            &planar,
            &mut scratch,
        )
        .expect("planar I420");
        let (y, u, v) = buffer.data();
        assert_eq!(&y[..4], &[10, 20, 30, 40]);
        assert_eq!(&u[..2], &[110, 120]);
        assert_eq!(&v[..2], &[210, 220]);

        // NV12 4x2 visible inside 4x4 padded buffer: 16 bytes Y + 8 bytes UV.
        let mut nv12 = vec![0u8; 24];
        nv12[..8].copy_from_slice(&[10, 20, 30, 40, 50, 60, 70, 80]);
        nv12[16..20].copy_from_slice(&[110, 210, 120, 220]);
        let nv12_buf = dshow_frame_to_i420(
            DShowVideoFormat {
                pixel_format: DShowPixelFormat::Nv12,
                width: 4,
                height: 2,
                stride_pixels: 4,
                buffer_height: 4,
                frame_rate: 30,
                bottom_up: false,
            },
            &nv12,
            &mut scratch,
        )
        .expect("nv12");
        assert_eq!(&nv12_buf.data().1[..2], &[110, 120]);

        // YUY2 4x2: 16 bytes.
        let yuy2 = [
            10u8, 100, 20, 200, 30, 50, 40, 60, 11, 120, 21, 220, 31, 70, 41, 80,
        ];
        assert!(
            dshow_frame_to_i420(
                DShowVideoFormat {
                    pixel_format: DShowPixelFormat::Yuy2,
                    width: 4,
                    height: 2,
                    stride_pixels: 4,
                    buffer_height: 2,
                    frame_rate: 30,
                    bottom_up: false,
                },
                &yuy2,
                &mut scratch,
            )
            .is_some()
        );

        // MJPEG 16x16.
        let mut rgb = image::RgbImage::new(16, 16);
        for pixel in rgb.pixels_mut() {
            *pixel = image::Rgb([40, 80, 120]);
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode(rgb.as_raw(), 16, 16, image::ExtendedColorType::Rgb8)
            .expect("encode");
        assert!(
            dshow_frame_to_i420(
                DShowVideoFormat {
                    pixel_format: DShowPixelFormat::Mjpeg,
                    width: 16,
                    height: 16,
                    stride_pixels: 16,
                    buffer_height: 16,
                    frame_rate: 30,
                    bottom_up: false,
                },
                &jpeg,
                &mut scratch,
            )
            .is_some()
        );

        // Odd dimensions are rejected cleanly.
        assert!(
            dshow_frame_to_i420(
                DShowVideoFormat {
                    pixel_format: DShowPixelFormat::I420,
                    width: 3,
                    height: 2,
                    stride_pixels: 4,
                    buffer_height: 2,
                    frame_rate: 30,
                    bottom_up: false,
                },
                &planar,
                &mut scratch,
            )
            .is_none()
        );
    }

    #[test]
    fn aspect_ratio_constants_match_camera_module() {
        assert!(is_widescreen(
            crate::camera::ASPECT_WIDTH * 80,
            crate::camera::ASPECT_HEIGHT * 80
        ));
    }
}
