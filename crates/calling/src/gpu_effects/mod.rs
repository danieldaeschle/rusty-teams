//! Background replacement on the GPU. The per-pixel work of `matte::refine` and
//! `composite::composite` runs as compute shaders; the small grids between them (guided
//! filter coefficients, background estimates) stay on the CPU, shared with the CPU path.
//!
//! A frame takes two submissions: the matte and its cell means, read back for the
//! estimates, then the composite of all three planes, read back into the frame.
//! Device errors turn the GPU path off for the rest of the call; transient wait timeouts
//! fall back to the CPU for that frame and only retire the GPU path after repeated consecutive
//! timeouts.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::composite::{
    BACKGROUND_SCALE, MIN_FOREGROUND_ALPHA, PersonGrid, PicturePlanes, WRAP_STRENGTH,
    estimate_from_means, reach,
};
use crate::mask::Mask;
use crate::matte::{
    CERTAINTY_RAMP, CHROMA_WEIGHT, Planes, RefineSettings, coefficients, guide_factor, small_guide,
};

/// `0` keeps camera effects on the CPU.
pub const GPU_EFFECTS_ENV: &str = "CALLING_GPU_EFFECTS";

/// A frame the GPU has not finished by then falls back to the CPU; 500 ms leaves headroom when
/// the iGPU is shared with VA-API encoding/VPP and segmentation while still capping stalls.
const WAIT: Duration = Duration::from_millis(500);
const WORKGROUP: u32 = 8;
const STORAGE_BUFFERS: u32 = 7;
const COMMON: &str = include_str!("common.wgsl");
// cells.wgsl sums 4x4 luma and 2x2 chroma cells.
const _: () = assert!(BACKGROUND_SCALE == 4);

#[derive(Clone, Debug, thiserror::Error)]
pub enum GpuError {
    #[error("GPU effects are off")]
    Disabled,
    #[error("no usable GPU: {0}")]
    NoAdapter(String),
    #[error("GPU device: {0}")]
    Device(String),
    #[error("GPU wait timed out")]
    Timeout,
    #[error("frame layout the GPU path does not handle")]
    Layout,
}

/// Whether the shaders can read `buffer`: they take rows in whole 4-byte words.
pub fn handles(buffer: &I420Buffer) -> bool {
    let (luma, blue, red) = buffer.strides();
    luma.is_multiple_of(4) && blue.is_multiple_of(4) && red == blue
}

/// Turned off by `GPU_EFFECTS_ENV=0`.
pub fn enabled_by_env() -> bool {
    std::env::var(GPU_EFFECTS_ENV).ok().as_deref() != Some("0")
}

/// Fields of a WGSL uniform, in declaration order; each is 4 bytes.
enum Field {
    U(u32),
    F(f32),
}

fn uniform(fields: &[Field]) -> Vec<u8> {
    debug_assert_eq!(fields.len() % 4, 0, "uniforms are padded to 16 bytes");
    fields
        .iter()
        .flat_map(|field| match field {
            Field::U(value) => value.to_le_bytes(),
            Field::F(value) => value.to_le_bytes(),
        })
        .collect()
}

fn float_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn groups(count: usize, per_group: u32) -> u32 {
    (count as u32).div_ceil(per_group)
}

/// Buffers by role, grown when a frame needs more and reused otherwise.
#[derive(Default)]
struct Pool {
    buffers: HashMap<&'static str, wgpu::Buffer>,
}

impl Pool {
    fn get(
        &mut self,
        device: &wgpu::Device,
        name: &'static str,
        size: usize,
        usage: wgpu::BufferUsages,
    ) -> wgpu::Buffer {
        let size = (size.max(16) as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        if let Some(buffer) = self
            .buffers
            .get(name)
            .filter(|buffer| buffer.size() >= size)
        {
            return buffer.clone();
        }
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(name),
            size,
            usage,
            mapped_at_creation: false,
        });
        self.buffers.insert(name, buffer.clone());
        buffer
    }

    fn discard(&mut self, name: &'static str) {
        self.buffers.remove(name);
    }
}

/// The chosen picture, uploaded once.
struct PictureOnGpu {
    id: u64,
    planes: [wgpu::Buffer; 3],
    /// Blurred cell means per plane, on the background grid.
    soft: [wgpu::Buffer; 3],
}

/// The device and its pipelines, made once per process: every camera start shares them, so
/// only the first one waits for the driver and the shader compiler.
struct Shared {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    failed: Arc<AtomicBool>,
    matte: wgpu::ComputePipeline,
    cells: wgpu::ComputePipeline,
    composite: wgpu::ComputePipeline,
}

/// `None` until the first camera start that composes a background. A missing or unusable GPU
/// stays cached; a device that failed is made again on the next camera start.
static SHARED: Mutex<Option<Result<Arc<Shared>, GpuError>>> = Mutex::new(None);

fn shared() -> Result<Arc<Shared>, GpuError> {
    let mut slot = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    match slot.as_ref() {
        Some(Ok(shared)) if shared.check().is_ok() => return Ok(shared.clone()),
        Some(Err(error @ (GpuError::Disabled | GpuError::NoAdapter(_)))) => {
            return Err(error.clone());
        }
        _ => {}
    }
    let opened = Shared::open().map(Arc::new);
    *slot = Some(opened.clone());
    opened
}

/// One camera's compositor: its own buffers on the shared device.
pub struct GpuEffects {
    gpu: Arc<Shared>,
    pool: Pool,
    picture: Option<PictureOnGpu>,
    /// Reusable cached staging buffer for GPU readback of cell means.
    cells_scratch: Vec<u8>,
}

/// Copies mapped GPU readback bytes into cached host memory.
///
/// On integrated GPUs without a `HOST_COHERENT | HOST_CACHED` Vulkan memory type
/// (such as Intel Meteor Lake / Arc), `wgpu` allocates `MAP_READ` buffers in
/// write-combining (WC) memory. Ordinary `memcpy` loads from WC memory do not
/// engage the 64-byte streaming load buffer and stall at ~15 MB/s (~100 ms per
/// 720p frame); SSE4.1 `movntdqa` loads fill that buffer and remain fast on
/// cached memory (where `movntdqa` behaves as a normal aligned load).
fn copy_from_readback(source: &[u8], destination: &mut [u8]) {
    assert_eq!(source.len(), destination.len());
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 was checked above and `source.len() == destination.len()`.
        unsafe {
            copy_from_readback_sse41(source, destination);
        }
        return;
    }
    destination.copy_from_slice(source);
}

/// # Safety
///
/// The caller must ensure the CPU supports SSE4.1 and `source.len() == destination.len()`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn copy_from_readback_sse41(source: &[u8], destination: &mut [u8]) {
    use std::arch::x86_64::{__m128i, _mm_mfence, _mm_storeu_si128, _mm_stream_load_si128};

    let length = source.len();
    let align_offset = source.as_ptr().align_offset(16).min(length);
    let (head_source, rest_source) = source.split_at(align_offset);
    let (head_destination, rest_destination) = destination.split_at_mut(align_offset);
    if !head_source.is_empty() {
        head_destination.copy_from_slice(head_source);
    }

    let body_length = rest_source.len() & !15;
    let (body_source, tail_source) = rest_source.split_at(body_length);
    let (body_destination, tail_destination) = rest_destination.split_at_mut(body_length);

    if body_length > 0 {
        let source_pointer = body_source.as_ptr();
        let destination_pointer = body_destination.as_mut_ptr();
        let mut offset = 0;
        while offset + 64 <= body_length {
            // SAFETY: `source_pointer` is 16-byte aligned because `rest_source` starts at
            // `align_offset`; `offset + 64 <= body_length` keeps all four 16-byte loads and
            // unaligned stores in bounds of disjoint slices.
            unsafe {
                let chunk_0 = _mm_stream_load_si128(source_pointer.add(offset).cast::<__m128i>());
                let chunk_1 =
                    _mm_stream_load_si128(source_pointer.add(offset + 16).cast::<__m128i>());
                let chunk_2 =
                    _mm_stream_load_si128(source_pointer.add(offset + 32).cast::<__m128i>());
                let chunk_3 =
                    _mm_stream_load_si128(source_pointer.add(offset + 48).cast::<__m128i>());
                _mm_storeu_si128(destination_pointer.add(offset).cast::<__m128i>(), chunk_0);
                _mm_storeu_si128(
                    destination_pointer.add(offset + 16).cast::<__m128i>(),
                    chunk_1,
                );
                _mm_storeu_si128(
                    destination_pointer.add(offset + 32).cast::<__m128i>(),
                    chunk_2,
                );
                _mm_storeu_si128(
                    destination_pointer.add(offset + 48).cast::<__m128i>(),
                    chunk_3,
                );
            }
            offset += 64;
        }
        while offset + 16 <= body_length {
            // SAFETY: `source_pointer` is 16-byte aligned and `offset + 16 <= body_length` keeps
            // the load and unaligned store in bounds of disjoint slices.
            unsafe {
                let chunk = _mm_stream_load_si128(source_pointer.add(offset).cast::<__m128i>());
                _mm_storeu_si128(destination_pointer.add(offset).cast::<__m128i>(), chunk);
            }
            offset += 16;
        }
        // Order weakly ordered WC `movntdqa` loads before buffer unmap or reuse (Intel SDM Vol. 2B).
        _mm_mfence();
    }

    if !tail_source.is_empty() {
        tail_destination.copy_from_slice(tail_source);
    }
}

const UPLOAD: wgpu::BufferUsages = wgpu::BufferUsages::STORAGE.union(wgpu::BufferUsages::COPY_DST);
const UNIFORM: wgpu::BufferUsages = wgpu::BufferUsages::UNIFORM.union(wgpu::BufferUsages::COPY_DST);
const RESULT: wgpu::BufferUsages = wgpu::BufferUsages::STORAGE.union(wgpu::BufferUsages::COPY_SRC);
const READBACK: wgpu::BufferUsages =
    wgpu::BufferUsages::MAP_READ.union(wgpu::BufferUsages::COPY_DST);

impl Shared {
    /// A hardware adapter with compute shaders; software rasterisers are slower than the CPU path.
    fn open() -> Result<Shared, GpuError> {
        if !enabled_by_env() {
            return Err(GpuError::Disabled);
        }
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
        }))
        .map_err(|error| GpuError::NoAdapter(error.to_string()))?;
        let info = adapter.get_info();
        if info.device_type == wgpu::DeviceType::Cpu {
            return Err(GpuError::NoAdapter(format!(
                "{} is a software renderer",
                info.name
            )));
        }
        if !adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        {
            return Err(GpuError::NoAdapter(format!(
                "{} has no compute shaders",
                info.name
            )));
        }
        if adapter.limits().max_storage_buffers_per_shader_stage < STORAGE_BUFFERS {
            return Err(GpuError::NoAdapter(format!(
                "{} binds too few storage buffers",
                info.name
            )));
        }
        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("camera effects"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits {
                    max_storage_buffers_per_shader_stage: STORAGE_BUFFERS,
                    ..wgpu::Limits::downlevel_defaults()
                }
                .using_resolution(adapter.limits())
                .using_alignment(adapter.limits()),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
            }),
        )
        .map_err(|error| GpuError::Device(error.to_string()))?;
        let failed = Arc::new(AtomicBool::new(false));
        {
            let failed = failed.clone();
            device.on_uncaptured_error(Arc::new(move |error| {
                eprintln!("camera effects GPU error: {error}");
                failed.store(true, Ordering::Relaxed);
            }));
        }
        {
            let failed = failed.clone();
            device.set_device_lost_callback(move |reason, message| {
                eprintln!("camera effects GPU lost ({reason:?}): {message}");
                failed.store(true, Ordering::Relaxed);
            });
        }
        let pipeline = |label: &'static str, source: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(format!("{COMMON}\n{source}").into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let shared = Shared {
            matte: pipeline("matte", include_str!("matte.wgsl")),
            cells: pipeline("cells", include_str!("cells.wgsl")),
            composite: pipeline("composite", include_str!("composite.wgsl")),
            adapter_name: info.name,
            device,
            queue,
            failed,
        };
        shared.check()?;
        Ok(shared)
    }

    fn check(&self) -> Result<(), GpuError> {
        if self.failed.load(Ordering::Relaxed) {
            Err(GpuError::Device("a GPU command failed".into()))
        } else {
            Ok(())
        }
    }

    /// Submits `encoder`, waits for it and hands the first `size` bytes of `readback` to `read`.
    fn finish<R>(
        &self,
        encoder: wgpu::CommandEncoder,
        readback: &wgpu::Buffer,
        size: usize,
        read: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, GpuError> {
        self.finish_with_wait(encoder, readback, size, WAIT, read)
    }

    fn finish_with_wait<R>(
        &self,
        encoder: wgpu::CommandEncoder,
        readback: &wgpu::Buffer,
        size: usize,
        wait: Duration,
        read: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, GpuError> {
        let submission = self.queue.submit(std::iter::once(encoder.finish()));
        let size = size as u64;
        let (sender, receiver) = std::sync::mpsc::channel();
        readback.map_async(wgpu::MapMode::Read, ..size, move |result| {
            let _ = sender.send(result);
        });
        let deadline = Instant::now() + wait;
        let mapped = self
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(wait),
            })
            .map_err(|error| match error {
                wgpu::PollError::Timeout => GpuError::Timeout,
                other => GpuError::Device(other.to_string()),
            })
            .and_then(|_| {
                receiver
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .map_err(|error| match error {
                        std::sync::mpsc::RecvTimeoutError::Timeout => GpuError::Timeout,
                        other => GpuError::Device(other.to_string()),
                    })?
                    .map_err(|error| GpuError::Device(error.to_string()))
            })
            // Before `read`: a frame written from a failed submission would be composed twice.
            .and_then(|()| self.check());
        if let Err(error) = mapped {
            readback.unmap();
            if matches!(error, GpuError::Timeout) && self.check().is_ok() {
                return Err(GpuError::Timeout);
            }
            // A lost or errored device: the next camera start opens a new one.
            self.failed.store(true, Ordering::Relaxed);
            return Err(error);
        }
        let result = read(&readback.get_mapped_range(..size));
        readback.unmap();
        Ok(result)
    }
}

impl GpuEffects {
    pub fn new() -> Result<GpuEffects, GpuError> {
        Ok(GpuEffects {
            gpu: shared()?,
            pool: Pool::default(),
            picture: None,
            cells_scratch: Vec::new(),
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.gpu.adapter_name
    }

    pub fn mark_failed(&self) {
        self.gpu.failed.store(true, Ordering::Relaxed);
    }

    fn check(&self) -> Result<(), GpuError> {
        self.gpu.check()
    }

    fn upload(
        &mut self,
        name: &'static str,
        data: &[u8],
        usage: wgpu::BufferUsages,
    ) -> wgpu::Buffer {
        let buffer = self.pool.get(&self.gpu.device, name, data.len(), usage);
        if data.len().is_multiple_of(4) {
            self.gpu.queue.write_buffer(&buffer, 0, data);
        } else {
            let mut padded = data.to_vec();
            padded.resize(data.len().next_multiple_of(4), 0);
            self.gpu.queue.write_buffer(&buffer, 0, &padded);
        }
        buffer
    }

    fn bind(&self, pipeline: &wgpu::ComputePipeline, buffers: &[&wgpu::Buffer]) -> wgpu::BindGroup {
        let entries: Vec<wgpu::BindGroupEntry> = buffers
            .iter()
            .enumerate()
            .map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding: binding as u32,
                resource: buffer.as_entire_binding(),
            })
            .collect();
        self.gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            })
    }

    fn refresh_picture(&mut self, picture: &PicturePlanes) {
        if self
            .picture
            .as_ref()
            .is_some_and(|gpu| gpu.id == picture.id)
        {
            return;
        }
        let buffer = |data: &[u8], label: &'static str| {
            let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (data.len().max(16) as u64).next_multiple_of(4),
                usage: UPLOAD,
                mapped_at_creation: false,
            });
            let mut padded = data.to_vec();
            padded.resize(buffer.size() as usize, 0);
            self.gpu.queue.write_buffer(&buffer, 0, &padded);
            buffer
        };
        self.picture = Some(PictureOnGpu {
            id: picture.id,
            planes: std::array::from_fn(|index| buffer(&picture.planes[index], "picture plane")),
            soft: std::array::from_fn(|index| {
                buffer(&float_bytes(&picture.soft[index].0), "picture soft")
            }),
        });
    }

    /// `matte::refine` and `composite::composite` of `mask` over `buffer`, with `picture` as the
    /// backdrop or the blurred background without one.
    pub fn compose(
        &mut self,
        buffer: &mut I420Buffer,
        mask: &Mask,
        picture: Option<&PicturePlanes>,
    ) -> Result<(), GpuError> {
        self.check()?;
        let (width, height) = (buffer.width() as usize, buffer.height() as usize);
        let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
        if !handles(buffer) {
            return Err(GpuError::Layout);
        }
        let (luma_pitch, chroma_pitch, _) = buffer.strides();
        let (luma_pitch, chroma_pitch) = (luma_pitch as usize, chroma_pitch as usize);
        let picture = picture.filter(|picture| picture.fits(width, height));
        let (cells_width, cells_height) = (
            width.div_ceil(BACKGROUND_SCALE),
            height.div_ceil(BACKGROUND_SCALE),
        );
        // composite.wgsl samples the picture's soft planes with the background grid's weights.
        if picture.is_some_and(|picture| {
            picture.soft.iter().any(|(_, soft_width, soft_height)| {
                (*soft_width, *soft_height) != (cells_width, cells_height)
            })
        }) {
            return Err(GpuError::Layout);
        }

        // The matte and the cell means it and the planes have on the background grid.
        let settings = RefineSettings::default();
        let (packed, prior, (small_width, small_height), mode) = if mask.matte {
            (
                vec![0f32; 4],
                mask.values.clone(),
                (mask.width, mask.height),
                1,
            )
        } else {
            let planes = Planes::of(buffer);
            let (guide, small_width, small_height) =
                small_guide(&planes, guide_factor(width, &settings));
            let prior = mask.resampled(small_width, small_height);
            let fitted = coefficients(&guide, &prior, small_width, small_height);
            let packed = (0..small_width * small_height)
                .flat_map(|index| {
                    [
                        fitted.slope[0][index],
                        fitted.slope[1][index],
                        fitted.slope[2][index],
                        fitted.offset[index],
                    ]
                })
                .collect();
            (packed, prior, (small_width, small_height), 0)
        };
        let (luma, blue, red) = buffer.data();
        let planes = [
            self.upload("luma", luma, UPLOAD),
            self.upload("blue", blue, UPLOAD),
            self.upload("red", red, UPLOAD),
        ];
        let plane_sizes = [luma.len(), blue.len(), red.len()];
        let fitted = self.upload("coefficients", &float_bytes(&packed), UPLOAD);
        let prior = self.upload("prior", &float_bytes(&prior), UPLOAD);
        let matte_params = self.upload(
            "matte params",
            &uniform(&[
                Field::U(width as u32),
                Field::U(height as u32),
                Field::U(luma_pitch as u32),
                Field::U(chroma_pitch as u32),
                Field::U(small_width as u32),
                Field::U(small_height as u32),
                Field::U(mode),
                Field::U(0),
                Field::F(settings.edge_low),
                Field::F(settings.edge_high),
                Field::F(settings.sure_person),
                Field::F(settings.sure_background),
                Field::F(CERTAINTY_RAMP),
                Field::F(CHROMA_WEIGHT),
                Field::F(0.),
                Field::F(0.),
            ]),
            UNIFORM,
        );
        let cell_params = self.upload(
            "cell params",
            &uniform(&[
                Field::U(width as u32),
                Field::U(height as u32),
                Field::U(luma_pitch as u32),
                Field::U(chroma_width as u32),
                Field::U(chroma_height as u32),
                Field::U(chroma_pitch as u32),
                Field::U(cells_width as u32),
                Field::U(cells_height as u32),
            ]),
            UNIFORM,
        );
        let matte = self.pool.get(
            &self.gpu.device,
            "matte",
            luma_pitch * height,
            wgpu::BufferUsages::STORAGE,
        );
        let cells_size = cells_width * cells_height * 16;
        let cells = self.pool.get(&self.gpu.device, "cells", cells_size, RESULT);
        let cells_readback =
            self.pool
                .get(&self.gpu.device, "cells readback", cells_size, READBACK);
        let matte_group = self.bind(
            &self.gpu.matte,
            &[
                &matte_params,
                &planes[0],
                &planes[1],
                &planes[2],
                &fitted,
                &prior,
                &matte,
            ],
        );
        let cells_group = self.bind(
            &self.gpu.cells,
            &[
                &cell_params,
                &planes[0],
                &planes[1],
                &planes[2],
                &matte,
                &cells,
            ],
        );
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.matte);
            pass.set_bind_group(0, &matte_group, &[]);
            pass.dispatch_workgroups(
                groups(luma_pitch / 4, WORKGROUP),
                groups(height, WORKGROUP),
                1,
            );
            pass.set_pipeline(&self.gpu.cells);
            pass.set_bind_group(0, &cells_group, &[]);
            pass.dispatch_workgroups(
                groups(cells_width, WORKGROUP),
                groups(cells_height, WORKGROUP),
                1,
            );
        }
        encoder.copy_buffer_to_buffer(&cells, 0, &cells_readback, 0, cells_size as u64);
        self.cells_scratch.resize(cells_size, 0);
        let scratch = &mut self.cells_scratch;
        if let Err(error) = self
            .gpu
            .finish(encoder, &cells_readback, cells_size, |bytes| {
                copy_from_readback(bytes, scratch);
            })
        {
            if matches!(error, GpuError::Timeout) {
                self.pool.discard("cells readback");
            }
            return Err(error);
        }
        let (cell_chunks, remainder) = self.cells_scratch.as_chunks::<16>();
        debug_assert!(remainder.is_empty());
        let mut person = Vec::with_capacity(cell_chunks.len());
        let mut luma_means = Vec::with_capacity(cell_chunks.len());
        let mut blue_means = Vec::with_capacity(cell_chunks.len());
        let mut red_means = Vec::with_capacity(cell_chunks.len());
        for cell in cell_chunks {
            person.push(f32::from_le_bytes(cell[0..4].try_into().expect("4 bytes")));
            luma_means.push(f32::from_le_bytes(cell[4..8].try_into().expect("4 bytes")));
            blue_means.push(f32::from_le_bytes(cell[8..12].try_into().expect("4 bytes")));
            red_means.push(f32::from_le_bytes(
                cell[12..16].try_into().expect("4 bytes"),
            ));
        }

        // Background estimates on the CPU, as `composite` makes them.
        let reach = reach(picture.is_some());
        let grid = PersonGrid::from_means(
            person,
            (cells_width, cells_height),
            reach,
            picture.is_some(),
        );
        let [luma_estimate, blue_estimate, red_estimate] = std::thread::scope(|scope| {
            let grid = &grid;
            let blue = scope.spawn(move || estimate_from_means(&blue_means, grid, reach));
            let red = scope.spawn(move || estimate_from_means(&red_means, grid, reach));
            [
                estimate_from_means(&luma_means, grid, reach),
                blue.join().expect("blue estimate"),
                red.join().expect("red estimate"),
            ]
        });
        let estimates = [
            self.upload("estimate luma", &float_bytes(&luma_estimate), UPLOAD),
            self.upload("estimate blue", &float_bytes(&blue_estimate), UPLOAD),
            self.upload("estimate red", &float_bytes(&red_estimate), UPLOAD),
        ];
        let wide = self.upload(
            "wide",
            &float_bytes(grid.wide.as_deref().unwrap_or(&[0.; 4])),
            UPLOAD,
        );
        if let Some(picture) = picture {
            self.refresh_picture(picture);
        }
        let dummy = self.pool.get(&self.gpu.device, "dummy", 16, UPLOAD);

        // The composite of each plane, read back into the frame.
        let offsets = [0, plane_sizes[0], plane_sizes[0] + plane_sizes[1]];
        let total = plane_sizes.iter().sum::<usize>();
        let output_readback = self
            .pool
            .get(&self.gpu.device, "output readback", total, READBACK);
        let outputs: [wgpu::Buffer; 3] = [
            self.pool
                .get(&self.gpu.device, "output luma", plane_sizes[0], RESULT),
            self.pool
                .get(&self.gpu.device, "output blue", plane_sizes[1], RESULT),
            self.pool
                .get(&self.gpu.device, "output red", plane_sizes[2], RESULT),
        ];
        const PARAMS: [&str; 3] = ["composite luma", "composite blue", "composite red"];
        let mut groups_by_plane = Vec::with_capacity(3);
        for index in 0..3 {
            let chroma = index > 0;
            let (plane_width, plane_height, pitch) = if chroma {
                (chroma_width, chroma_height, chroma_pitch)
            } else {
                (width, height, luma_pitch)
            };
            let params = self.upload(
                PARAMS[index],
                &uniform(&[
                    Field::U(plane_width as u32),
                    Field::U(plane_height as u32),
                    Field::U(pitch as u32),
                    Field::U(width as u32),
                    Field::U(height as u32),
                    Field::U(luma_pitch as u32),
                    Field::U(u32::from(chroma)),
                    Field::U(cells_width as u32),
                    Field::U(cells_height as u32),
                    Field::U(plane_width as u32),
                    Field::U(u32::from(picture.is_some())),
                    Field::U(0),
                    Field::F(WRAP_STRENGTH),
                    Field::F(MIN_FOREGROUND_ALPHA),
                    Field::F(0.),
                    Field::F(0.),
                ]),
                UNIFORM,
            );
            let (backdrop, soft) = match self.picture.as_ref().filter(|_| picture.is_some()) {
                Some(gpu) => (&gpu.planes[index], &gpu.soft[index]),
                None => (&dummy, &dummy),
            };
            let group = self.bind(
                &self.gpu.composite,
                &[
                    &params,
                    &planes[index],
                    &matte,
                    &estimates[index],
                    backdrop,
                    soft,
                    &wide,
                    &outputs[index],
                ],
            );
            groups_by_plane.push((group, pitch, plane_height));
        }
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.composite);
            for (group, pitch, plane_height) in &groups_by_plane {
                pass.set_bind_group(0, group, &[]);
                pass.dispatch_workgroups(
                    groups(pitch / 4, WORKGROUP),
                    groups(*plane_height, WORKGROUP),
                    1,
                );
            }
        }
        for index in 0..3 {
            encoder.copy_buffer_to_buffer(
                &outputs[index],
                0,
                &output_readback,
                offsets[index] as u64,
                plane_sizes[index] as u64,
            );
        }
        let (luma, blue, red) = buffer.data_mut();
        let result = self.gpu.finish(encoder, &output_readback, total, |bytes| {
            for (index, plane) in [luma, blue, red].into_iter().enumerate() {
                copy_from_readback(&bytes[offsets[index]..][..plane_sizes[index]], plane);
            }
        });
        if matches!(result, Err(GpuError::Timeout)) {
            self.pool.discard("output readback");
        }
        result
    }
}

#[cfg(test)]
mod tests;
