//! Background replacement on the GPU. `matte::refine`, `composite::PersonGrid`,
//! `composite::estimate_from_means`, and `composite::composite` run as compute shaders in a
//! single submission per frame; only the small guided filter coefficients stay on the CPU.
//!
//! Device errors turn the GPU path off for the rest of the call; transient wait timeouts
//! fall back to the CPU for that frame and only retire the GPU path after repeated consecutive
//! timeouts.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::composite::{
    BACKGROUND_SCALE, Backdrop, ESTIMATE_REGULARISER, MIN_FOREGROUND_ALPHA, PicturePlanes,
    WRAP_PASSES, WRAP_RADIUS, WRAP_STRENGTH, reach,
};
use crate::gpu_compositor::{
    GpuComposeError, GpuCompositor, GpuCompositorFactory, GpuOpenInfo, GpuPollStatus,
    IN_FLIGHT_MAX_WAIT,
};
use crate::mask::Mask;
use crate::matte::{
    CERTAINTY_RAMP, CHROMA_WEIGHT, GuideScratch, Planes, RefineSettings, guide_factor,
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

pub type GpuError = GpuComposeError;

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

fn write_uniform<const N: usize>(fields: &[Field; N]) -> [u8; 64] {
    debug_assert_eq!(N % 4, 0, "uniforms are padded to 16 bytes");
    debug_assert!(N * 4 <= 64);
    let mut out = [0u8; 64];
    for (index, field) in fields.iter().enumerate() {
        let bytes = match field {
            Field::U(value) => value.to_le_bytes(),
            Field::F(value) => value.to_le_bytes(),
        };
        out[index * 4..index * 4 + 4].copy_from_slice(&bytes);
    }
    out
}

fn fill_float_bytes(dst: &mut Vec<u8>, values: &[f32]) {
    dst.clear();
    dst.reserve(values.len() * 4);
    for value in values {
        dst.extend_from_slice(&value.to_le_bytes());
    }
}

fn groups(count: usize, per_group: u32) -> u32 {
    (count as u32).div_ceil(per_group)
}

/// Buffers by role, grown when a frame needs more and reused otherwise.
#[derive(Default)]
struct Pool {
    buffers: HashMap<&'static str, wgpu::Buffer>,
    /// Incremented whenever any buffer is created or discarded so cached bind groups rebuild.
    generation: u64,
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
        self.generation = self.generation.wrapping_add(1);
        buffer
    }

    fn discard(&mut self, name: &'static str) {
        if self.buffers.remove(name).is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlanKey {
    width: usize,
    height: usize,
    luma_pitch: usize,
    chroma_pitch: usize,
    plane_sizes: [usize; 3],
    small_width: usize,
    small_height: usize,
    mode: u32,
    picture_id: Option<u64>,
    reach: (usize, usize),
    pool_generation: u64,
}

/// Cached bind groups and buffer handles for steady-state frames with unchanged layout and
/// backdrop, avoiding ~20 `create_bind_group` calls and 7 constant uniform uploads per frame.
struct FramePlan {
    key: PlanKey,
    fitted: wgpu::Buffer,
    prior: wgpu::Buffer,
    planes: [wgpu::Buffer; 3],
    outputs: [wgpu::Buffer; 3],
    output_readback: wgpu::Buffer,
    stamp: wgpu::Buffer,
    matte_group: wgpu::BindGroup,
    cells_group: wgpu::BindGroup,
    prep_group: wgpu::BindGroup,
    box_passes: Vec<(wgpu::BindGroup, wgpu::BindGroup)>,
    finalize_group: wgpu::BindGroup,
    composite_groups: [(wgpu::BindGroup, usize, usize); 3],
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
    /// Held while a frame is composed, so overlapping camera workers never submit at the same
    /// time. Keeps the submission a worker stopped waiting for, which outlives that worker.
    in_flight: Mutex<Option<InFlight>>,
    matte: wgpu::ComputePipeline,
    cells: wgpu::ComputePipeline,
    prep: wgpu::ComputePipeline,
    box_h: wgpu::ComputePipeline,
    box_v: wgpu::ComputePipeline,
    finalize: wgpu::ComputePipeline,
    composite: wgpu::ComputePipeline,
}

/// `None` until the first camera start that composes a background. Explicit disable stays cached;
/// transient `NoAdapter` errors and failed devices retry on a later open.
static SHARED: Mutex<Option<Result<Arc<Shared>, GpuError>>> = Mutex::new(None);

fn open_or_reuse_shared<T>(
    slot: &mut Option<Result<Arc<T>, GpuError>>,
    is_healthy: impl Fn(&T) -> bool,
    open: impl FnOnce() -> Result<T, GpuError>,
) -> Result<(Arc<T>, bool), GpuError> {
    match slot.as_ref() {
        Some(Ok(shared)) if is_healthy(shared) => return Ok((shared.clone(), true)),
        Some(Err(GpuError::Disabled)) => return Err(GpuError::Disabled),
        _ => {}
    }
    let opened = open().map(Arc::new);
    *slot = match &opened {
        Ok(_) | Err(GpuError::Disabled) => Some(opened.clone()),
        Err(_) => None,
    };
    opened.map(|shared| (shared, false))
}

fn shared() -> Result<(Arc<Shared>, bool), GpuError> {
    let mut slot = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    open_or_reuse_shared(&mut slot, |shared| shared.check().is_ok(), Shared::open)
}

/// A submission that was not finished when the wait for it ended.
struct InFlight {
    submission: wgpu::SubmissionIndex,
    since: Instant,
}

fn try_lock_compose<T>(lock: &Mutex<T>) -> Result<MutexGuard<'_, T>, GpuError> {
    match lock.try_lock() {
        Ok(guard) => Ok(guard),
        Err(TryLockError::WouldBlock) => Err(GpuError::Busy),
        Err(TryLockError::Poisoned(poison)) => Ok(poison.into_inner()),
    }
}

/// One camera's compositor: its own buffers on the shared device.
pub struct GpuEffects {
    gpu: Arc<Shared>,
    open_info: GpuOpenInfo,
    pool: Pool,
    picture: Option<PictureOnGpu>,
    plan: Option<FramePlan>,
    frame: u32,
    #[cfg(test)]
    plan_rebuilds: usize,
    /// The next frame never runs, as when the GPU drops its submission.
    #[cfg(test)]
    drop_submission: bool,
    /// Reusable staging buffer for uploading packed `f32` slices without per-frame allocations.
    upload_scratch: Vec<u8>,
    /// Reusable scratch buffers for CPU-side guide downscaling and guided-filter coefficients.
    guide_scratch: GuideScratch,
}

/// [`GpuCompositorFactory`] backed by [`GpuEffects`].
#[derive(Debug, Default, Clone, Copy)]
pub struct WgpuCompositorFactory;

impl GpuCompositorFactory for WgpuCompositorFactory {
    fn handles_layout(&self, buffer: &I420Buffer) -> bool {
        handles(buffer)
    }

    fn open(&self) -> Result<Box<dyn GpuCompositor>, GpuComposeError> {
        Ok(Box::new(GpuEffects::new()?))
    }
}

/// Whether the GPU ran the submission that wrote `bytes`. The Metal backend of `wgpu` reports a
/// failed submission as done, and the buffer then still holds an older frame.
fn carries_stamp(bytes: &[u8], stamp: [u8; STAMP_SIZE]) -> bool {
    bytes.ends_with(&stamp)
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
/// The number of the frame, copied behind its planes.
const STAMP_SIZE: usize = 4;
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
        let estimate_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("estimate"),
            source: wgpu::ShaderSource::Wgsl(include_str!("estimate.wgsl").into()),
        });
        let estimate_pipeline = |label: &'static str, entry: &'static str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: None,
                module: &estimate_module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let shared = Shared {
            matte: pipeline("matte", include_str!("matte.wgsl")),
            cells: pipeline("cells", include_str!("cells.wgsl")),
            prep: estimate_pipeline("estimate prep", "prep"),
            box_h: estimate_pipeline("estimate box_h", "box_h"),
            box_v: estimate_pipeline("estimate box_v", "box_v"),
            finalize: estimate_pipeline("estimate finalize", "finalize"),
            composite: pipeline("composite", include_str!("composite.wgsl")),
            adapter_name: info.name,
            device,
            queue,
            failed,
            in_flight: Mutex::new(None),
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
    /// When the wait times out on a healthy device, stores the in-flight submission in `in_flight`.
    fn finish<R>(
        &self,
        encoder: wgpu::CommandEncoder,
        readback: &wgpu::Buffer,
        size: usize,
        in_flight: &mut Option<InFlight>,
        read: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, GpuError> {
        self.finish_with_wait(encoder, readback, size, WAIT, in_flight, read)
    }

    fn poll_in_flight(&self, in_flight: &mut Option<InFlight>) -> Result<GpuPollStatus, GpuError> {
        let Some(work) = in_flight else {
            return Ok(GpuPollStatus::Ready);
        };
        match self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(work.submission.clone()),
            timeout: Some(Duration::ZERO),
        }) {
            Ok(_) => {
                self.check()?;
                *in_flight = None;
                Ok(GpuPollStatus::Ready)
            }
            Err(wgpu::PollError::Timeout) => {
                self.check()?;
                Ok(GpuPollStatus::Pending)
            }
            Err(other) => {
                self.failed.store(true, Ordering::Relaxed);
                *in_flight = None;
                Err(GpuError::Device(other.to_string()))
            }
        }
    }

    fn finish_with_wait<R>(
        &self,
        encoder: wgpu::CommandEncoder,
        readback: &wgpu::Buffer,
        size: usize,
        wait: Duration,
        in_flight: &mut Option<InFlight>,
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
                submission_index: Some(submission.clone()),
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
                *in_flight = Some(InFlight {
                    submission,
                    since: Instant::now(),
                });
                return Err(GpuError::Timeout);
            }
            *in_flight = None;
            // A lost or errored device: the next camera start opens a new one.
            self.failed.store(true, Ordering::Relaxed);
            return Err(error);
        }
        *in_flight = None;
        let result = read(&readback.get_mapped_range(..size));
        readback.unmap();
        Ok(result)
    }
}

impl GpuEffects {
    pub fn new() -> Result<GpuEffects, GpuError> {
        let (gpu, reused) = shared()?;
        let open_info = GpuOpenInfo {
            adapter_name: gpu.adapter_name.clone(),
            reused,
        };
        Ok(GpuEffects {
            gpu,
            open_info,
            pool: Pool::default(),
            picture: None,
            plan: None,
            frame: 0,
            #[cfg(test)]
            plan_rebuilds: 0,
            #[cfg(test)]
            drop_submission: false,
            upload_scratch: Vec::new(),
            guide_scratch: GuideScratch::default(),
        })
    }

    pub fn adapter_name(&self) -> &str {
        &self.open_info.adapter_name
    }

    pub fn reused(&self) -> bool {
        self.open_info.reused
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
        debug_assert!(buffers.len() <= 8);
        let dummy = &buffers[0];
        let mut entries: [wgpu::BindGroupEntry<'_>; 8] =
            std::array::from_fn(|index| wgpu::BindGroupEntry {
                binding: index as u32,
                resource: dummy.as_entire_binding(),
            });
        for (index, buffer) in buffers.iter().enumerate() {
            entries[index] = wgpu::BindGroupEntry {
                binding: index as u32,
                resource: buffer.as_entire_binding(),
            };
        }
        self.gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries[..buffers.len()],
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
        let device = &self.gpu.device;
        let queue = &self.gpu.queue;
        let scratch = &mut self.upload_scratch;
        let mut make_buffer = |data: &[u8], label: &'static str| {
            let size = (data.len().max(16) as u64).next_multiple_of(4);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: UPLOAD,
                mapped_at_creation: false,
            });
            scratch.clear();
            scratch.extend_from_slice(data);
            scratch.resize(size as usize, 0);
            queue.write_buffer(&buffer, 0, scratch);
            buffer
        };
        let planes =
            std::array::from_fn(|index| make_buffer(&picture.planes[index], "picture plane"));
        let mut soft_bytes = Vec::new();
        let soft = std::array::from_fn(|index| {
            fill_float_bytes(&mut soft_bytes, &picture.soft[index].0);
            make_buffer(&soft_bytes, "picture soft")
        });
        self.picture = Some(PictureOnGpu {
            id: picture.id,
            planes,
            soft,
        });
    }

    fn write_padded(&mut self, buffer: &wgpu::Buffer, data: &[u8]) {
        if data.len().is_multiple_of(4) {
            self.gpu.queue.write_buffer(buffer, 0, data);
        } else {
            self.upload_scratch.clear();
            self.upload_scratch.extend_from_slice(data);
            self.upload_scratch
                .resize(data.len().next_multiple_of(4), 0);
            self.gpu.queue.write_buffer(buffer, 0, &self.upload_scratch);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_plan(
        &mut self,
        width: usize,
        height: usize,
        chroma_width: usize,
        chroma_height: usize,
        luma_pitch: usize,
        chroma_pitch: usize,
        plane_sizes: [usize; 3],
        cells_width: usize,
        cells_height: usize,
        small_width: usize,
        small_height: usize,
        mode: u32,
        picture_id: Option<u64>,
        (radius, passes): (usize, usize),
        settings: &RefineSettings,
    ) -> FramePlan {
        let fitted_size = if mode == 1 {
            16
        } else {
            small_width * small_height * 16
        };
        let prior_size = small_width * small_height * 4;
        let fitted = self
            .pool
            .get(&self.gpu.device, "coefficients", fitted_size, UPLOAD);
        if mode == 1 {
            self.gpu.queue.write_buffer(&fitted, 0, &[0u8; 16]);
        }
        let prior = self.pool.get(&self.gpu.device, "prior", prior_size, UPLOAD);
        let planes = [
            self.pool
                .get(&self.gpu.device, "luma", plane_sizes[0], UPLOAD),
            self.pool
                .get(&self.gpu.device, "blue", plane_sizes[1], UPLOAD),
            self.pool
                .get(&self.gpu.device, "red", plane_sizes[2], UPLOAD),
        ];

        let matte_bytes = write_uniform(&[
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
        ]);
        let matte_params = self.upload("matte params", &matte_bytes, UNIFORM);
        let cell_bytes = write_uniform(&[
            Field::U(width as u32),
            Field::U(height as u32),
            Field::U(luma_pitch as u32),
            Field::U(chroma_width as u32),
            Field::U(chroma_height as u32),
            Field::U(chroma_pitch as u32),
            Field::U(cells_width as u32),
            Field::U(cells_height as u32),
        ]);
        let cell_params = self.upload("cell params", &cell_bytes[..32], UNIFORM);
        let has_picture = picture_id.is_some();
        let estimate_bytes = write_uniform(&[
            Field::U(cells_width as u32),
            Field::U(cells_height as u32),
            Field::U(radius as u32),
            Field::U(u32::from(has_picture)),
            Field::F(ESTIMATE_REGULARISER),
            Field::F(0.),
            Field::F(0.),
            Field::F(0.),
        ]);
        let estimate_params = self.upload("estimate params", &estimate_bytes[..32], UNIFORM);
        let wrap_params = has_picture.then(|| {
            let wrap_bytes = write_uniform(&[
                Field::U(cells_width as u32),
                Field::U(cells_height as u32),
                Field::U(WRAP_RADIUS as u32),
                Field::U(1),
                Field::F(ESTIMATE_REGULARISER),
                Field::F(0.),
                Field::F(0.),
                Field::F(0.),
            ]);
            self.upload("wrap params", &wrap_bytes[..32], UNIFORM)
        });
        let matte = self.pool.get(
            &self.gpu.device,
            "matte",
            luma_pitch * height,
            wgpu::BufferUsages::STORAGE,
        );
        let cells_size = cells_width * cells_height * 16;
        let cells = self.pool.get(
            &self.gpu.device,
            "cells",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let weighted_a = self.pool.get(
            &self.gpu.device,
            "weighted a",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let weighted_b = self.pool.get(
            &self.gpu.device,
            "weighted b",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let plain_a = self.pool.get(
            &self.gpu.device,
            "plain a",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let plain_b = self.pool.get(
            &self.gpu.device,
            "plain b",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let estimate_tmp = self.pool.get(
            &self.gpu.device,
            "estimate tmp",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let estimates = self.pool.get(
            &self.gpu.device,
            "estimates",
            cells_size,
            wgpu::BufferUsages::STORAGE,
        );
        let (wrap_a, wrap_b) = if has_picture {
            (
                Some(self.pool.get(
                    &self.gpu.device,
                    "wrap a",
                    cells_size,
                    wgpu::BufferUsages::STORAGE,
                )),
                Some(self.pool.get(
                    &self.gpu.device,
                    "wrap b",
                    cells_size,
                    wgpu::BufferUsages::STORAGE,
                )),
            )
        } else {
            (None, None)
        };
        let dummy = self.pool.get(&self.gpu.device, "dummy", 16, UPLOAD);
        let total = plane_sizes.iter().sum::<usize>();
        let output_readback = self.pool.get(
            &self.gpu.device,
            "output readback",
            total + STAMP_SIZE,
            READBACK,
        );
        let stamp = self
            .pool
            .get(&self.gpu.device, "stamp", STAMP_SIZE, UPLOAD | RESULT);
        let outputs: [wgpu::Buffer; 3] = [
            self.pool
                .get(&self.gpu.device, "output luma", plane_sizes[0], RESULT),
            self.pool
                .get(&self.gpu.device, "output blue", plane_sizes[1], RESULT),
            self.pool
                .get(&self.gpu.device, "output red", plane_sizes[2], RESULT),
        ];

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
        let prep_group = self.bind(&self.gpu.prep, &[&estimate_params, &cells, &weighted_a]);

        let mut box_passes =
            Vec::with_capacity(passes * 2 + if has_picture { WRAP_PASSES } else { 0 });
        let mut push_box =
            |params_buf: &wgpu::Buffer, src_buf: &wgpu::Buffer, dst_buf: &wgpu::Buffer| {
                let h_group = self.bind(&self.gpu.box_h, &[params_buf, src_buf, &estimate_tmp]);
                let v_group = self.bind(&self.gpu.box_v, &[params_buf, &estimate_tmp, dst_buf]);
                box_passes.push((h_group, v_group));
            };

        let mut weighted_cur = &weighted_a;
        let mut weighted_next = &weighted_b;
        let mut plain_cur = &cells;
        let mut plain_next = &plain_a;
        for pass_index in 0..passes {
            push_box(&estimate_params, weighted_cur, weighted_next);
            std::mem::swap(&mut weighted_cur, &mut weighted_next);
            push_box(&estimate_params, plain_cur, plain_next);
            plain_cur = plain_next;
            plain_next = if pass_index % 2 == 0 {
                &plain_b
            } else {
                &plain_a
            };
        }

        let wrap_final = if let (Some(wrap_params), Some(wrap_a), Some(wrap_b)) =
            (&wrap_params, &wrap_a, &wrap_b)
        {
            let mut wrap_cur = &cells;
            let mut wrap_next = wrap_a;
            for pass_index in 0..WRAP_PASSES {
                push_box(wrap_params, wrap_cur, wrap_next);
                wrap_cur = wrap_next;
                wrap_next = if pass_index % 2 == 0 { wrap_b } else { wrap_a };
            }
            wrap_cur
        } else {
            &cells
        };

        let finalize_group = self.bind(
            &self.gpu.finalize,
            &[
                &estimate_params,
                weighted_cur,
                &estimates,
                plain_cur,
                wrap_final,
            ],
        );

        const PARAMS: [&str; 3] = ["composite luma", "composite blue", "composite red"];
        let composite_groups = std::array::from_fn(|index| {
            let chroma = index > 0;
            let (plane_width, plane_height, pitch) = if chroma {
                (chroma_width, chroma_height, chroma_pitch)
            } else {
                (width, height, luma_pitch)
            };
            let params_bytes = write_uniform(&[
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
                Field::U(u32::from(has_picture)),
                Field::U(index as u32),
                Field::F(WRAP_STRENGTH),
                Field::F(MIN_FOREGROUND_ALPHA),
                Field::F(0.),
                Field::F(0.),
            ]);
            let params = self.upload(PARAMS[index], &params_bytes, UNIFORM);
            let (backdrop, soft) = match self.picture.as_ref().filter(|_| has_picture) {
                Some(gpu) => (&gpu.planes[index], &gpu.soft[index]),
                None => (&dummy, &dummy),
            };
            let group = self.bind(
                &self.gpu.composite,
                &[
                    &params,
                    &planes[index],
                    &matte,
                    &estimates,
                    backdrop,
                    soft,
                    &outputs[index],
                ],
            );
            (group, pitch, plane_height)
        });

        FramePlan {
            key: PlanKey {
                width,
                height,
                luma_pitch,
                chroma_pitch,
                plane_sizes,
                small_width,
                small_height,
                mode,
                picture_id,
                reach: (radius, passes),
                pool_generation: self.pool.generation,
            },
            fitted,
            prior,
            planes,
            outputs,
            output_readback,
            stamp,
            matte_group,
            cells_group,
            prep_group,
            box_passes,
            finalize_group,
            composite_groups,
        }
    }

    /// `matte::refine` and `composite::composite` of `mask` over `buffer`, with `backdrop`
    /// behind the person. `None` blurs the background.
    pub fn compose<'a>(
        &mut self,
        buffer: &mut I420Buffer,
        mask: &Mask,
        backdrop: impl Into<Backdrop<'a>>,
    ) -> Result<(), GpuError> {
        self.check()?;
        let (width, height) = (buffer.width() as usize, buffer.height() as usize);
        let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
        if !handles(buffer) {
            return Err(GpuError::Layout);
        }
        let (luma_pitch, chroma_pitch, _) = buffer.strides();
        let (luma_pitch, chroma_pitch) = (luma_pitch as usize, chroma_pitch as usize);
        let backdrop = backdrop.into().fitting(width, height);
        let picture = backdrop.picture();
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

        // Prevent an overlapping camera worker (e.g. after a detached EffectsThread::drop)
        // from submitting concurrently onto the same shared wgpu::Queue.
        let shared = self.gpu.clone();
        let mut in_flight = try_lock_compose(&shared.in_flight)?;
        if shared.poll_in_flight(&mut in_flight)? == GpuPollStatus::Pending {
            // Counts as a timeout once it hangs, so that a new camera also gets to the rebuild.
            let hangs = in_flight
                .as_ref()
                .is_some_and(|work| work.since.elapsed() > IN_FLIGHT_MAX_WAIT);
            return Err(if hangs {
                GpuError::Timeout
            } else {
                GpuError::Busy
            });
        }

        if let Some(picture) = picture {
            self.refresh_picture(picture);
        }

        let settings = RefineSettings::default();
        let ((small_width, small_height), mode) = if mask.matte {
            ((mask.width, mask.height), 1)
        } else {
            let planes = Planes::of(buffer);
            (
                self.guide_scratch
                    .compute(&planes, guide_factor(width, &settings), mask),
                0,
            )
        };
        let (luma, blue, red) = buffer.data();
        let plane_sizes = [luma.len(), blue.len(), red.len()];
        let picture_id = picture.map(|picture| picture.id);
        let wanted_key = PlanKey {
            width,
            height,
            luma_pitch,
            chroma_pitch,
            plane_sizes,
            small_width,
            small_height,
            mode,
            picture_id,
            reach: reach(backdrop),
            pool_generation: self.pool.generation,
        };
        if self.plan.as_ref().is_none_or(|plan| plan.key != wanted_key) {
            let plan = self.build_plan(
                width,
                height,
                chroma_width,
                chroma_height,
                luma_pitch,
                chroma_pitch,
                plane_sizes,
                cells_width,
                cells_height,
                small_width,
                small_height,
                mode,
                picture_id,
                reach(backdrop),
                &settings,
            );
            self.plan = Some(plan);
            #[cfg(test)]
            {
                self.plan_rebuilds += 1;
            }
        }

        // Upload only the per-frame dynamic buffers; uniforms and bind groups stay cached.
        let (fitted_buf, prior_buf, plane_bufs) = {
            let plan = self.plan.as_ref().expect("frame plan built above");
            (plan.fitted.clone(), plan.prior.clone(), plan.planes.clone())
        };
        if mode == 1 {
            fill_float_bytes(&mut self.upload_scratch, &mask.values);
            self.gpu
                .queue
                .write_buffer(&prior_buf, 0, &self.upload_scratch);
        } else {
            let slope = self.guide_scratch.slope();
            let offset = self.guide_scratch.offset();
            let count = small_width * small_height;
            self.upload_scratch.clear();
            self.upload_scratch.reserve(count * 16);
            for index in 0..count {
                self.upload_scratch
                    .extend_from_slice(&slope[0][index].to_le_bytes());
                self.upload_scratch
                    .extend_from_slice(&slope[1][index].to_le_bytes());
                self.upload_scratch
                    .extend_from_slice(&slope[2][index].to_le_bytes());
                self.upload_scratch
                    .extend_from_slice(&offset[index].to_le_bytes());
            }
            self.gpu
                .queue
                .write_buffer(&fitted_buf, 0, &self.upload_scratch);
            fill_float_bytes(&mut self.upload_scratch, self.guide_scratch.prior());
            self.gpu
                .queue
                .write_buffer(&prior_buf, 0, &self.upload_scratch);
        }
        self.write_padded(&plane_bufs[0], luma);
        self.write_padded(&plane_bufs[1], blue);
        self.write_padded(&plane_bufs[2], red);

        let plan = self.plan.as_ref().expect("frame plan built above");
        let cell_gx = groups(cells_width, WORKGROUP);
        let cell_gy = groups(cells_height, WORKGROUP);
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.matte);
            pass.set_bind_group(0, &plan.matte_group, &[]);
            pass.dispatch_workgroups(
                groups(luma_pitch / 4, WORKGROUP),
                groups(height, WORKGROUP),
                1,
            );
        }
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.cells);
            pass.set_bind_group(0, &plan.cells_group, &[]);
            pass.dispatch_workgroups(cell_gx, cell_gy, 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.prep);
            pass.set_bind_group(0, &plan.prep_group, &[]);
            pass.dispatch_workgroups(cell_gx, cell_gy, 1);
        }
        for (h_group, v_group) in &plan.box_passes {
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.gpu.box_h);
                pass.set_bind_group(0, h_group, &[]);
                pass.dispatch_workgroups(cell_gx, cell_gy, 1);
            }
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.gpu.box_v);
                pass.set_bind_group(0, v_group, &[]);
                pass.dispatch_workgroups(cell_gx, cell_gy, 1);
            }
        }
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.finalize);
            pass.set_bind_group(0, &plan.finalize_group, &[]);
            pass.dispatch_workgroups(cell_gx, cell_gy, 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.gpu.composite);
            for (group, pitch, plane_height) in &plan.composite_groups {
                pass.set_bind_group(0, group, &[]);
                pass.dispatch_workgroups(
                    groups(pitch / 4, WORKGROUP),
                    groups(*plane_height, WORKGROUP),
                    1,
                );
            }
        }

        let offsets = [0, plane_sizes[0], plane_sizes[0] + plane_sizes[1]];
        let total = plane_sizes.iter().sum::<usize>();
        for index in 0..3 {
            encoder.copy_buffer_to_buffer(
                &plan.outputs[index],
                0,
                &plan.output_readback,
                offsets[index] as u64,
                plane_sizes[index] as u64,
            );
        }
        self.frame = self.frame.wrapping_add(1);
        let stamp = self.frame.to_le_bytes();
        (self.gpu.queue).write_buffer(&plan.stamp, 0, &stamp);
        encoder.copy_buffer_to_buffer(
            &plan.stamp,
            0,
            &plan.output_readback,
            total as u64,
            STAMP_SIZE as u64,
        );
        #[cfg(test)]
        if std::mem::take(&mut self.drop_submission) {
            encoder = self.gpu.device.create_command_encoder(&Default::default());
        }
        let (luma, blue, red) = buffer.data_mut();
        let result = self.gpu.finish(
            encoder,
            &plan.output_readback,
            total + STAMP_SIZE,
            &mut in_flight,
            |bytes| {
                if !carries_stamp(bytes, stamp) {
                    return false;
                }
                for (index, plane) in [luma, blue, red].into_iter().enumerate() {
                    copy_from_readback(&bytes[offsets[index]..][..plane_sizes[index]], plane);
                }
                true
            },
        );
        if matches!(result, Err(GpuError::Timeout)) {
            self.pool.discard("output readback");
            self.plan = None;
            // Its upload may be lost with the frame, and no number tells.
            self.picture = None;
        }
        if result? {
            return Ok(());
        }
        self.mark_failed();
        Err(GpuError::Device("the GPU did not finish the frame".into()))
    }
}

impl GpuCompositor for GpuEffects {
    fn open_info(&self) -> &GpuOpenInfo {
        &self.open_info
    }

    fn compose(
        &mut self,
        buffer: &mut I420Buffer,
        mask: &Mask,
        backdrop: Backdrop,
    ) -> Result<(), GpuComposeError> {
        GpuEffects::compose(self, buffer, mask, backdrop)
    }

    fn poll_in_flight(&mut self) -> Result<GpuPollStatus, GpuComposeError> {
        self.check()?;
        match try_lock_compose(&self.gpu.in_flight) {
            Ok(mut in_flight) => self.gpu.poll_in_flight(&mut in_flight),
            // Another worker composes: `compose` answers Busy as long as it does.
            Err(_) => Ok(GpuPollStatus::Ready),
        }
    }

    fn mark_failed(&self) {
        GpuEffects::mark_failed(self);
    }
}

#[cfg(test)]
mod tests;
