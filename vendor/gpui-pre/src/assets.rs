use crate::{DevicePixels, Pixels, Result, SharedString, Size, size};
use smallvec::SmallVec;

use image::{Delay, Frame, RgbaImage};
use std::{
    borrow::Cow,
    fmt,
    hash::Hash,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
};

/// A source of assets for this app to use.
pub trait AssetSource: 'static + Send + Sync {
    /// Load the given asset from the source path.
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>>;

    /// List the assets at the given path.
    fn list(&self, path: &str) -> Result<Vec<SharedString>>;
}

impl AssetSource for () {
    fn load(&self, _path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(None)
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

/// A unique identifier for the image cache
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ImageId(pub usize);

#[derive(PartialEq, Eq, Hash, Clone)]
#[expect(missing_docs)]
pub struct RenderImageParams {
    pub image_id: ImageId,
    pub frame_index: usize,
}

/// Planar or semi-planar 4:2:0 YUV layout supported by GPU-accelerated video upload.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum YuvFormat {
    /// Three separate planes: full-resolution Y, half-resolution U, half-resolution V.
    I420,
    /// Two planes: full-resolution Y, interleaved half-resolution UV.
    Nv12,
}

/// Matrix and range used to convert YUV samples to RGB.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum YuvColorSpace {
    /// ITU-R BT.601 limited range (Y in 16..=235, U/V in 16..=240); matches `libyuv::I420ToARGB`.
    Bt601Limited,
    /// ITU-R BT.709 limited range (Y in 16..=235, U/V in 16..=240).
    Bt709Limited,
    /// ITU-R BT.601 full range (0..=255).
    Bt601Full,
    /// ITU-R BT.709 full range (0..=255).
    Bt709Full,
}

/// Raw YUV plane storage shared cheaply via `Arc` between `RenderImage` and the GPU atlas queue.
#[derive(Debug)]
pub struct YuvPlanes {
    /// Pixel format (`I420` or `Nv12`).
    pub format: YuvFormat,
    /// Matrix and range for RGB conversion.
    pub color_space: YuvColorSpace,
    /// Source luma width in pixels.
    pub src_width: u32,
    /// Source luma height in pixels.
    pub src_height: u32,
    /// Target atlas tile width in pixels (GPU scales from `src_width` -> `target_width`).
    pub target_width: u32,
    /// Target atlas tile height in pixels (GPU scales from `src_height` -> `target_height`).
    pub target_height: u32,
    /// Row stride in bytes for `y_plane`.
    pub y_stride: u32,
    /// Row stride in bytes for `u_or_uv_plane`.
    pub uv_stride: u32,
    /// Row stride in bytes for `v_plane` (unused for `Nv12`).
    pub v_stride: u32,
    /// Full-resolution luma plane.
    pub y_plane: Vec<u8>,
    /// Half-resolution U plane (`I420`) or interleaved UV plane (`Nv12`).
    pub u_or_uv_plane: Vec<u8>,
    /// Half-resolution V plane (`I420`); empty for `Nv12`.
    pub v_plane: Vec<u8>,
    /// Mirror horizontally during GPU conversion (used for local camera self-view).
    pub flip_horizontal: bool,
}

/// A cheaply cloneable handle to a raw 4:2:0 YUV video frame for GPU YUV->BGRA conversion.
#[derive(Clone, Debug)]
pub struct YuvImage(pub Arc<YuvPlanes>);

impl YuvImage {
    /// Wrap raw YUV planes for GPU conversion.
    pub fn new(planes: YuvPlanes) -> Self {
        Self(Arc::new(planes))
    }

    /// Returns whether all plane lengths and strides are sufficient for `src_width x src_height`.
    pub fn is_valid(&self) -> bool {
        let p = &self.0;
        if p.src_width < 2 || p.src_height < 2 || p.target_width == 0 || p.target_height == 0 {
            return false;
        }
        let Some(y_needed) = (p.y_stride as usize)
            .checked_mul(p.src_height as usize - 1)
            .and_then(|rows| rows.checked_add(p.src_width as usize))
        else {
            return false;
        };
        if p.y_stride < p.src_width || p.y_plane.len() < y_needed {
            return false;
        }
        let cw = p.src_width.div_ceil(2);
        let ch = p.src_height.div_ceil(2);
        match p.format {
            YuvFormat::I420 => {
                let Some(u_needed) = (p.uv_stride as usize)
                    .checked_mul(ch as usize - 1)
                    .and_then(|rows| rows.checked_add(cw as usize))
                else {
                    return false;
                };
                let Some(v_needed) = (p.v_stride as usize)
                    .checked_mul(ch as usize - 1)
                    .and_then(|rows| rows.checked_add(cw as usize))
                else {
                    return false;
                };
                p.uv_stride >= cw
                    && p.v_stride >= cw
                    && p.u_or_uv_plane.len() >= u_needed
                    && p.v_plane.len() >= v_needed
            }
            YuvFormat::Nv12 => {
                let Some(row_bytes) = (cw as usize).checked_mul(2) else {
                    return false;
                };
                let Some(uv_needed) = (p.uv_stride as usize)
                    .checked_mul(ch as usize - 1)
                    .and_then(|rows| rows.checked_add(row_bytes))
                else {
                    return false;
                };
                (p.uv_stride as usize) >= row_bytes && p.u_or_uv_plane.len() >= uv_needed
            }
        }
    }
}

enum RenderImageData {
    Frames(SmallVec<[Frame; 1]>),
    Yuv {
        yuv: YuvImage,
        fallback: OnceLock<Frame>,
    },
}

/// A cached and processed image, in BGRA format (or raw 4:2:0 YUV for GPU conversion).
pub struct RenderImage {
    /// The ID associated with this image
    pub id: ImageId,
    /// The scale factor of this image on render.
    pub(crate) scale_factor: f32,
    data: RenderImageData,
}

impl PartialEq for RenderImage {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for RenderImage {}

static NEXT_RENDER_IMAGE_ID: AtomicUsize = AtomicUsize::new(0);

static YUV_ON_GPU: AtomicBool = AtomicBool::new(false);

/// Whether the renderer converts YUV images on a real graphics card. Otherwise BGRA images are
/// cheaper: the fallback here is slow and runs while the window draws.
pub fn yuv_on_gpu() -> bool {
    YUV_ON_GPU.load(SeqCst)
}

/// Set by the renderer when it opens or loses its device.
pub fn set_yuv_on_gpu(on: bool) {
    YUV_ON_GPU.store(on, SeqCst);
}

impl RenderImage {
    /// Create a new image from the given data.
    pub fn new(data: impl Into<SmallVec<[Frame; 1]>>) -> Self {
        Self {
            id: ImageId(NEXT_RENDER_IMAGE_ID.fetch_add(1, SeqCst)),
            scale_factor: 1.0,
            data: RenderImageData::Frames(data.into()),
        }
    }

    /// Create a single-frame image backed by raw 4:2:0 YUV planes for GPU conversion and scaling.
    /// Returns `None` if `yuv` has invalid dimensions, strides, or plane lengths.
    /// Platforms or drivers without GPU YUV atlas support lazily fall back to CPU BGRA conversion.
    pub fn from_yuv(yuv: YuvImage) -> Option<Self> {
        yuv.is_valid().then(|| Self {
            id: ImageId(NEXT_RENDER_IMAGE_ID.fetch_add(1, SeqCst)),
            scale_factor: 1.0,
            data: RenderImageData::Yuv {
                yuv,
                fallback: OnceLock::new(),
            },
        })
    }

    /// Returns the raw YUV frame when this image is YUV-backed and `frame_index == 0`.
    pub fn yuv_image(&self, frame_index: usize) -> Option<&YuvImage> {
        match &self.data {
            RenderImageData::Yuv { yuv, .. } if frame_index == 0 => Some(yuv),
            _ => None,
        }
    }

    /// Convert this image into a byte slice (BGRA).
    pub fn as_bytes(&self, frame_index: usize) -> Option<&[u8]> {
        match &self.data {
            RenderImageData::Frames(frames) => frames
                .get(frame_index)
                .map(|frame| frame.buffer().as_raw().as_slice()),
            RenderImageData::Yuv { yuv, fallback } if frame_index == 0 => {
                let frame = fallback.get_or_init(|| yuv_to_bgra_frame(yuv));
                Some(frame.buffer().as_raw().as_slice())
            }
            RenderImageData::Yuv { .. } => None,
        }
    }

    /// Get the size of this image, in pixels.
    pub fn size(&self, frame_index: usize) -> Size<DevicePixels> {
        match &self.data {
            RenderImageData::Frames(frames) => frames
                .get(frame_index)
                .map(|frame| {
                    let (width, height) = frame.buffer().dimensions();
                    size(width.into(), height.into())
                })
                .unwrap_or_default(),
            RenderImageData::Yuv { yuv, .. } if frame_index == 0 => {
                size(yuv.0.target_width.into(), yuv.0.target_height.into())
            }
            RenderImageData::Yuv { .. } => Size::default(),
        }
    }

    /// Get the size of this image, in pixels for display, adjusted for the scale factor.
    pub(crate) fn render_size(&self, frame_index: usize) -> Size<Pixels> {
        self.size(frame_index)
            .map(|v| (v.0 as f32 / self.scale_factor).into())
    }

    /// Get the delay of this frame from the previous
    pub fn delay(&self, frame_index: usize) -> Delay {
        match &self.data {
            RenderImageData::Frames(frames) => frames
                .get(frame_index)
                .map(|frame| frame.delay())
                .unwrap_or(Delay::from_numer_denom_ms(100, 1)),
            RenderImageData::Yuv { .. } => Delay::from_numer_denom_ms(100, 1),
        }
    }

    /// Get the number of frames for this image.
    pub fn frame_count(&self) -> usize {
        match &self.data {
            RenderImageData::Frames(frames) => frames.len(),
            RenderImageData::Yuv { .. } => 1,
        }
    }
}

#[inline]
fn sample_plane_bilinear(
    plane: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    step: usize,
    offset: usize,
    u: f32,
    v: f32,
) -> f32 {
    let fx = (u * width as f32 - 0.5).clamp(0.0, (width - 1) as f32);
    let fy = (v * height as f32 - 0.5).clamp(0.0, (height - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let row0 = y0 * stride;
    let row1 = y1 * stride;
    let p00 = f32::from(plane[row0 + x0 * step + offset]);
    let p10 = f32::from(plane[row0 + x1 * step + offset]);
    let p01 = f32::from(plane[row1 + x0 * step + offset]);
    let p11 = f32::from(plane[row1 + x1 * step + offset]);
    let top = p00 + (p10 - p00) * tx;
    let bot = p01 + (p11 - p01) * tx;
    (top + (bot - top) * ty) / 255.0
}

/// CPU fallback converting `YuvImage` to a tightly packed BGRA `Frame` using bilinear sampling
/// matching the GPU shader when the GPU atlas path is unavailable (headless tests, non-wgpu
/// backends, or `CALLING_GPU_VIDEO=0`).
fn yuv_to_bgra_frame(yuv: &YuvImage) -> Frame {
    if !yuv.is_valid() {
        return Frame::new(RgbaImage::new(1, 1));
    }
    let p = &yuv.0;
    let dst_w = p.target_width as usize;
    let dst_h = p.target_height as usize;
    let src_w = p.src_width as usize;
    let src_h = p.src_height as usize;
    let cw = src_w.div_ceil(2);
    let ch = src_h.div_ceil(2);
    let y_stride = p.y_stride as usize;
    let uv_stride = p.uv_stride as usize;
    let v_stride = p.v_stride as usize;
    let inv_dst_w = 1.0 / dst_w as f32;
    let inv_dst_h = 1.0 / dst_h as f32;
    let mut bgra = vec![0u8; dst_w * dst_h * 4];

    for dy in 0..dst_h {
        let v = (dy as f32 + 0.5) * inv_dst_h;
        for dx in 0..dst_w {
            let sample_dx = if p.flip_horizontal { dst_w - 1 - dx } else { dx };
            let u = (sample_dx as f32 + 0.5) * inv_dst_w;
            let y_val = sample_plane_bilinear(&p.y_plane, src_w, src_h, y_stride, 1, 0, u, v);
            let (u_val, v_val) = match p.format {
                YuvFormat::I420 => (
                    sample_plane_bilinear(&p.u_or_uv_plane, cw, ch, uv_stride, 1, 0, u, v),
                    sample_plane_bilinear(&p.v_plane, cw, ch, v_stride, 1, 0, u, v),
                ),
                YuvFormat::Nv12 => (
                    sample_plane_bilinear(&p.u_or_uv_plane, cw, ch, uv_stride, 2, 0, u, v),
                    sample_plane_bilinear(&p.u_or_uv_plane, cw, ch, uv_stride, 2, 1, u, v),
                ),
            };
            let (r, g, b) = match p.color_space {
                YuvColorSpace::Bt601Limited => {
                    let y = (y_val - 16.0 / 255.0) * (255.0 / 219.0);
                    let u = (u_val - 128.0 / 255.0) * (255.0 / 224.0);
                    let v = (v_val - 128.0 / 255.0) * (255.0 / 224.0);
                    (
                        y + 1.402 * v,
                        y - 0.344_136_3 * u - 0.714_136_3 * v,
                        y + 1.772 * u,
                    )
                }
                YuvColorSpace::Bt709Limited => {
                    let y = (y_val - 16.0 / 255.0) * (255.0 / 219.0);
                    let u = (u_val - 128.0 / 255.0) * (255.0 / 224.0);
                    let v = (v_val - 128.0 / 255.0) * (255.0 / 224.0);
                    (
                        y + 1.5748 * v,
                        y - 0.187_324 * u - 0.468_124 * v,
                        y + 1.8556 * u,
                    )
                }
                YuvColorSpace::Bt601Full => {
                    let u = u_val - 128.0 / 255.0;
                    let v = v_val - 128.0 / 255.0;
                    (
                        y_val + 1.402 * v,
                        y_val - 0.344_136_3 * u - 0.714_136_3 * v,
                        y_val + 1.772 * u,
                    )
                }
                YuvColorSpace::Bt709Full => {
                    let u = u_val - 128.0 / 255.0;
                    let v = v_val - 128.0 / 255.0;
                    (
                        y_val + 1.5748 * v,
                        y_val - 0.187_324 * u - 0.468_124 * v,
                        y_val + 1.8556 * u,
                    )
                }
            };
            let out = (dy * dst_w + dx) * 4;
            bgra[out] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            bgra[out + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            bgra[out + 2] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            bgra[out + 3] = 255;
        }
    }
    Frame::new(RgbaImage::from_raw(p.target_width, p.target_height, bgra).expect("valid bgra"))
}

impl fmt::Debug for RenderImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dims = match &self.data {
            RenderImageData::Frames(frames) => frames.first().map(|f| f.buffer().dimensions()),
            RenderImageData::Yuv { yuv, .. } => Some((yuv.0.target_width, yuv.0.target_height)),
        };
        f.debug_struct("ImageData")
            .field("id", &self.id)
            .field("size", &dims)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smallvec::SmallVec;

    #[test]
    fn empty_render_image_does_not_panic() {
        let image = RenderImage::new(SmallVec::new());
        assert_eq!(image.frame_count(), 0);
        assert_eq!(image.size(0), Size::default());
        assert_eq!(image.as_bytes(0), None);
        assert_eq!(image.render_size(0), Size::default());
        assert_eq!(image.delay(0), Delay::from_numer_denom_ms(100, 1));
        let _ = format!("{image:?}");
    }
}
