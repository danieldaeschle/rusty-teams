use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calling::{VideoHub, VideoKey, VideoPicture, VideoPixelFormat, VideoSurface, YuvPicture};
use gpui_kit::*;
use image::{Frame, RgbaImage};

const STALE_AFTER: Duration = Duration::from_millis(2500);

struct Shown {
    image: Arc<RenderImage>,
    updated: Instant,
}

#[derive(Default)]
pub struct CallPictures {
    shown: HashMap<VideoKey, Shown>,
}

pub(crate) fn render_image(picture: VideoPicture) -> Option<Arc<RenderImage>> {
    let bytes = RgbaImage::from_raw(picture.width, picture.height, picture.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(bytes)])))
}

fn render_yuv_image(yuv: YuvPicture) -> Option<Arc<RenderImage>> {
    let image = YuvImage::new(YuvPlanes {
        format: match yuv.format {
            VideoPixelFormat::I420 => YuvFormat::I420,
            VideoPixelFormat::Nv12 => YuvFormat::Nv12,
        },
        color_space: YuvColorSpace::Bt601Limited,
        src_width: yuv.src_width,
        src_height: yuv.src_height,
        target_width: yuv.width,
        target_height: yuv.height,
        y_stride: yuv.y_stride,
        uv_stride: yuv.uv_stride,
        v_stride: yuv.v_stride,
        y_plane: yuv.y,
        u_or_uv_plane: yuv.u_or_uv,
        v_plane: yuv.v,
        flip_horizontal: yuv.flip_horizontal,
    });
    RenderImage::from_yuv(image).map(Arc::new)
}

fn render_surface(surface: VideoSurface) -> Option<Arc<RenderImage>> {
    match surface {
        VideoSurface::Bgra(picture) => render_image(picture),
        VideoSurface::Yuv(yuv) => render_yuv_image(yuv),
    }
}

impl CallPictures {
    /// Takes the waiting pictures; false when there was none.
    pub fn apply(&mut self, hub: &VideoHub, cx: &mut App) -> bool {
        // The window may have opened, or lost its graphics card, since the last pictures.
        calling::video_frame::set_window_takes_yuv(yuv_on_gpu());
        let now = Instant::now();
        let mut changed = false;
        for (key, surface) in hub.drain_surfaces() {
            let surface = Arc::try_unwrap(surface).unwrap_or_else(|shared| (*shared).clone());
            let Some(image) = render_surface(surface) else {
                continue;
            };
            if let Some(previous) = self.shown.insert(
                key,
                Shown {
                    image,
                    updated: now,
                },
            ) {
                cx.drop_image(previous.image, None);
            }
            changed = true;
        }
        changed
    }

    pub fn live(&self, key: &VideoKey, now: Instant) -> Option<Arc<RenderImage>> {
        self.shown
            .get(key)
            .filter(|shown| {
                *key == VideoKey::Screen
                    || now.saturating_duration_since(shown.updated) < STALE_AFTER
            })
            .map(|shown| shown.image.clone())
    }

    /// True if any non-screen video transitioned past [`STALE_AFTER`] between `previous` and
    /// `now`, so callers can trigger a redraw to clear the stale frame without polling every tick.
    pub fn has_newly_stale(&self, previous: Instant, now: Instant) -> bool {
        self.shown.iter().any(|(key, shown)| {
            *key != VideoKey::Screen
                && previous.saturating_duration_since(shown.updated) < STALE_AFTER
                && now.saturating_duration_since(shown.updated) >= STALE_AFTER
        })
    }

    /// Pixels of the last picture, also when it is too old to show: a pause does not change the
    /// shape of a camera.
    pub fn size(&self, key: &VideoKey) -> Option<(u32, u32)> {
        let size = self.shown.get(key)?.image.size(0);
        Some((size.width.0 as u32, size.height.0 as u32))
    }

    pub fn forget(&mut self, key: &VideoKey, cx: &mut App) {
        if let Some(previous) = self.shown.remove(key) {
            cx.drop_image(previous.image, None);
        }
    }

    pub fn clear(&mut self, cx: &mut App) {
        for (_, previous) in self.shown.drain() {
            cx.drop_image(previous.image, None);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::sync::Arc;

    use super::{render_image, render_surface, render_yuv_image};
    use calling::video_frame::{
        VideoPicture, VideoPixelFormat, VideoSurface, YuvPicture, gpu_video_enabled,
        picture_from_i420, set_window_takes_yuv, surface_from_i420,
    };
    use calling::video_pattern::{PatternKind, pattern_frame};
    use gpui_kit::{AtlasKey, PlatformAtlas, RenderImageParams};
    use gpui_wgpu::{WgpuAtlas, wgpu};

    /// As a window with a graphics card says it. False with `CALLING_GPU_VIDEO=0`.
    fn raw_video() -> bool {
        set_window_takes_yuv(true);
        gpu_video_enabled()
    }

    fn gpu_device_and_queue() -> Option<(Arc<wgpu::Device>, Arc<wgpu::Queue>, String)> {
        let rt = tokio::runtime::Builder::new_current_thread().build().ok()?;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = rt
            .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: None,
            }))
            .ok()?;
        let name = adapter.get_info().name;
        let (device, queue) = rt
            .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .ok()?;
        Some((Arc::new(device), Arc::new(queue), name))
    }

    fn compare_bgra(label: &str, gpu: &[u8], cpu: &[u8], max_over_two_pct: usize) {
        assert_eq!(gpu.len(), cpu.len(), "{label}: buffer length mismatch");
        let mut max_diff = 0u8;
        let mut over_two = 0usize;
        let mut sum_diff = 0u64;
        for (&g, &c) in gpu.iter().zip(cpu) {
            let d = g.abs_diff(c);
            max_diff = max_diff.max(d);
            sum_diff += u64::from(d);
            if d > 2 {
                over_two += 1;
            }
        }
        let total = gpu.len();
        let mean_diff = sum_diff as f64 / total as f64;
        eprintln!("{label}: mean_diff={mean_diff:.3}, max_diff={max_diff}, >2={over_two}/{total}");
        assert!(
            over_two * 100 <= total * max_over_two_pct,
            "{label}: too many bytes differ by >2 ({over_two}/{total}, max_diff={max_diff})"
        );
    }

    fn synthetic_nv12_picture(
        src_width: u32,
        src_height: u32,
        target_width: u32,
        target_height: u32,
        extra_stride: u32,
        flip_horizontal: bool,
    ) -> YuvPicture {
        let y_stride = src_width + extra_stride;
        let uv_stride = src_width + extra_stride;
        let mut y = vec![0u8; y_stride as usize * src_height as usize];
        for row in 0..src_height as usize {
            for col in 0..src_width as usize {
                // Smooth horizontal gradient across BT.601 limited Y [16..235]
                y[row * y_stride as usize + col] = 16 + ((col * 219) / src_width as usize) as u8;
            }
        }
        let chroma_h = src_height.div_ceil(2) as usize;
        let chroma_w = src_width.div_ceil(2) as usize;
        let mut uv = vec![128u8; uv_stride as usize * chroma_h];
        for row in 0..chroma_h {
            for col in 0..chroma_w {
                let u = 16 + ((col * 224) / chroma_w) as u8;
                let v = 16 + ((row * 224) / chroma_h) as u8;
                let off = row * uv_stride as usize + col * 2;
                uv[off] = u;
                uv[off + 1] = v;
            }
        }
        YuvPicture {
            format: VideoPixelFormat::Nv12,
            src_width,
            src_height,
            width: target_width,
            height: target_height,
            y_stride,
            uv_stride,
            v_stride: 0,
            y,
            u_or_uv: uv,
            v: Vec::new(),
            flip_horizontal,
        }
    }

    #[test]
    fn gpu_yuv_atlas_matches_libyuv_bt601_on_demo_pattern_frames() {
        raw_video();
        let Some((device, queue, adapter_name)) = gpu_device_and_queue() else {
            return;
        };
        eprintln!("testing WgpuAtlas YUV->BGRA on {adapter_name}");
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        for (idx, kind) in [PatternKind::Camera, PatternKind::Screen]
            .into_iter()
            .enumerate()
        {
            let i420_cpu = pattern_frame(kind, 0);
            let cpu_pic = picture_from_i420(i420_cpu, 2560).expect("cpu picture");
            let i420_gpu = pattern_frame(kind, 0);
            let surface = surface_from_i420(i420_gpu, 2560, false).expect("gpu surface");
            let VideoSurface::Yuv(yuv) = surface else {
                return;
            };
            let image = render_yuv_image(yuv).expect("valid yuv render image");
            let yuv_handle = image.yuv_image(0).expect("yuv image");
            let key = AtlasKey::Image(RenderImageParams {
                image_id: image.id,
                frame_index: 0,
            });
            let tile = atlas
                .get_or_insert_yuv(key.clone(), yuv_handle)
                .expect("yuv insert")
                .expect("gpu yuv tile");
            atlas.before_frame();
            let gpu_bgra = atlas.read_tile_bytes(tile);
            atlas.remove(&key);

            compare_bgra(
                &format!("demo_pattern #{idx} ({}x{})", cpu_pic.width, cpu_pic.height),
                &gpu_bgra,
                &cpu_pic.bgra,
                2,
            );
        }
    }

    #[test]
    fn gpu_yuv_atlas_nv12_scaled_and_flipped_matches_libyuv() {
        if !raw_video() {
            return;
        }
        let Some((device, queue, _)) = gpu_device_and_queue() else {
            return;
        };
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        let yuv = synthetic_nv12_picture(1280, 720, 640, 360, 64, true);
        let cpu_pic = yuv.to_bgra();
        assert_eq!((cpu_pic.width, cpu_pic.height), (640, 360));

        let image = render_yuv_image(yuv).expect("valid nv12 render image");
        let yuv_handle = image.yuv_image(0).expect("yuv image");
        let key = AtlasKey::Image(RenderImageParams {
            image_id: image.id,
            frame_index: 0,
        });
        let tile = atlas
            .get_or_insert_yuv(key.clone(), yuv_handle)
            .expect("nv12 insert")
            .expect("gpu nv12 tile");
        atlas.before_frame();
        let gpu_bgra = atlas.read_tile_bytes(tile);
        atlas.remove(&key);

        compare_bgra(
            "nv12_1280x720_to_640x360_flipped",
            &gpu_bgra,
            &cpu_pic.bgra,
            2,
        );
    }

    #[test]
    fn gpu_yuv_atlas_batches_gallery_tiles_and_resizes_without_bleed() {
        if !raw_video() {
            return;
        }
        let Some((device, queue, _)) = gpu_device_and_queue() else {
            return;
        };
        let atlas = WgpuAtlas::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
        // Batch 9 tiles in a single before_frame() flush (3x3 gallery)
        let mut tiles = Vec::new();
        for i in 0..9u32 {
            let y_val = 40 + (i as u8) * 20;
            let yuv = YuvPicture {
                format: VideoPixelFormat::I420,
                src_width: 64,
                src_height: 36,
                width: 32,
                height: 18,
                y_stride: 64,
                uv_stride: 32,
                v_stride: 32,
                y: vec![y_val; 64 * 36],
                u_or_uv: vec![128; 32 * 18],
                v: vec![128; 32 * 18],
                flip_horizontal: false,
            };
            let expected = yuv.to_bgra();
            let image = render_yuv_image(yuv).expect("valid gallery tile");
            let yuv_handle = image.yuv_image(0).expect("yuv image");
            let key = AtlasKey::Image(RenderImageParams {
                image_id: image.id,
                frame_index: 0,
            });
            let tile = atlas
                .get_or_insert_yuv(key.clone(), yuv_handle)
                .expect("gallery insert")
                .expect("gpu gallery tile");
            tiles.push((key, tile, expected, i));
        }
        atlas.before_frame();
        for (key, tile, expected, i) in tiles {
            let actual = atlas.read_tile_bytes(tile);
            compare_bgra(&format!("gallery_tile_{i}"), &actual, &expected.bgra, 0);
            atlas.remove(&key);
        }

        // Now upload a small bright green frame into the same scratch slot after a larger frame
        // to ensure UV half-texel clamping prevents bleed from the unused scratch padding.
        let large_yuv = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 128,
            src_height: 72,
            width: 64,
            height: 36,
            y_stride: 128,
            uv_stride: 64,
            v_stride: 64,
            y: vec![82; 128 * 72], // bright red in BT.601
            u_or_uv: vec![90; 64 * 36],
            v: vec![240; 64 * 36],
            flip_horizontal: false,
        };
        let large_img = render_yuv_image(large_yuv).expect("large");
        let large_key = AtlasKey::Image(RenderImageParams {
            image_id: large_img.id,
            frame_index: 0,
        });
        let _ = atlas
            .get_or_insert_yuv(large_key.clone(), large_img.yuv_image(0).unwrap())
            .unwrap()
            .unwrap();
        atlas.before_frame();
        atlas.remove(&large_key);

        let small_yuv = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 32,
            src_height: 18,
            width: 32,
            height: 18,
            y_stride: 32,
            uv_stride: 16,
            v_stride: 16,
            y: vec![145; 32 * 18], // bright green in BT.601
            u_or_uv: vec![54; 16 * 9],
            v: vec![34; 16 * 9],
            flip_horizontal: false,
        };
        let expected_small = small_yuv.to_bgra();
        let small_img = render_yuv_image(small_yuv).expect("small");
        let small_key = AtlasKey::Image(RenderImageParams {
            image_id: small_img.id,
            frame_index: 0,
        });
        let small_tile = atlas
            .get_or_insert_yuv(small_key.clone(), small_img.yuv_image(0).unwrap())
            .unwrap()
            .unwrap();
        atlas.before_frame();
        let actual_small = atlas.read_tile_bytes(small_tile);
        atlas.remove(&small_key);
        // Every border pixel must be pure green with zero red bleed from the previous larger frame.
        compare_bgra(
            "shrink_no_edge_bleed",
            &actual_small,
            &expected_small.bgra,
            0,
        );
    }

    #[test]
    fn render_yuv_image_cpu_fallback_matches_libyuv() {
        raw_video();
        let i420_cpu = pattern_frame(PatternKind::Camera, 0);
        let cpu_pic = picture_from_i420(i420_cpu, 2560).expect("cpu picture");
        let i420_yuv = pattern_frame(PatternKind::Camera, 0);
        let surface = surface_from_i420(i420_yuv, 2560, false).expect("yuv surface");
        let VideoSurface::Yuv(yuv) = surface else {
            return;
        };
        let image = render_yuv_image(yuv).expect("valid yuv render image");
        let fallback_bgra = image.as_bytes(0).expect("cpu fallback bytes");
        compare_bgra("cpu_fallback_as_bytes", fallback_bgra, &cpu_pic.bgra, 0);

        // Invalid YuvPicture (truncated plane) is rejected cleanly by render_surface.
        let invalid = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 16,
            src_height: 16,
            width: 16,
            height: 16,
            y_stride: 16,
            uv_stride: 8,
            v_stride: 8,
            y: vec![0; 4],
            u_or_uv: vec![128; 4],
            v: vec![128; 4],
            flip_horizontal: false,
        };
        assert!(render_surface(VideoSurface::Yuv(invalid)).is_none());

        // Alternating dark/bright columns shrunk 2:1 must average via bilinear filtering
        // instead of nearest-neighbor aliasing to all-dark or all-bright.
        let mut striped_y = vec![0u8; 16 * 8];
        for row in 0..8 {
            for col in 0..16 {
                striped_y[row * 16 + col] = if col % 2 == 0 { 16 } else { 235 };
            }
        }
        let striped = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 16,
            src_height: 8,
            width: 8,
            height: 4,
            y_stride: 16,
            uv_stride: 8,
            v_stride: 8,
            y: striped_y,
            u_or_uv: vec![128; 8 * 4],
            v: vec![128; 8 * 4],
            flip_horizontal: false,
        };
        let striped_img = render_yuv_image(striped).expect("valid striped image");
        let bytes = striped_img.as_bytes(0).expect("filtered fallback bytes");
        assert_eq!(bytes.len(), 8 * 4 * 4);
        // Averaged Y=(16+235)/2=125.5 -> ~128 neutral gray on every pixel (not 0 or 255).
        for px in bytes.chunks_exact(4) {
            assert!(
                (115..=140).contains(&px[0])
                    && (115..=140).contains(&px[1])
                    && (115..=140).contains(&px[2]),
                "expected mid-gray bilinear average, got {px:?}"
            );
        }
    }

    #[test]
    fn render_image_new_and_from_yuv_share_unique_image_ids() {
        let bgra_a = render_image(VideoPicture::solid(4, 4, 10, 20, 30)).expect("bgra a");
        let yuv = YuvPicture {
            format: VideoPixelFormat::I420,
            src_width: 4,
            src_height: 4,
            width: 4,
            height: 4,
            y_stride: 4,
            uv_stride: 2,
            v_stride: 2,
            y: vec![128; 16],
            u_or_uv: vec![128; 4],
            v: vec![128; 4],
            flip_horizontal: false,
        };
        let yuv_a = render_yuv_image(yuv.clone()).expect("yuv a");
        let bgra_b = render_image(VideoPicture::solid(4, 4, 40, 50, 60)).expect("bgra b");
        let yuv_b = render_yuv_image(yuv).expect("yuv b");

        let ids = [bgra_a.id, yuv_a.id, bgra_b.id, yuv_b.id];
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j], "image IDs must never collide: {ids:?}");
            }
        }
    }
}
