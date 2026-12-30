//! Records raw camera frames and replays clips through the call's background effect pipeline.
//!
//! Legacy single-clip mode:
//!   effect_frames <out_dir> [--seconds 5] [--picture <png or jpg>] [--every 3] [--raw <dir>]
//!
//! Record mode (writes `raw_0000.png`.. and `clip.json` with real timestamps):
//!   effect_frames --record <clip_dir> [--seconds 10] [--every 1] [--camera <part of its name>]
//!
//! Replay mode (measures `#1334` Step 1 metrics through `MaskSource` + propagate + refine + CPU/GPU composite):
//!   effect_frames --replay <clip_or_dir> [<out_dir>]
//!     [--model mediapipe|pp-humanseg|all] (on macOS also vision-balanced|vision-fast, in `all` too)
//!     [--device auto|cpu|gpu] (our own models only, Vision decides for itself)
//!     [--picture <png or jpg>]
//!     [--latency-ms <ms>]
//!     [--stride <1|2|3>]
//!     [--no-realtime]
//!     [--no-gpu]
//!     [--save-frames]
//!     [--json <path>]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calling::background::BackgroundPicture;
use calling::blur::{BlurSettings, MaskInference, MaskSource};
use calling::camera::{CameraCaptureStats, list_cameras, start_camera};
use calling::composite::{Backdrop, PicturePlanes, composite};
use calling::devices::DeviceChoice;
use calling::effect_metrics::{
    ClipAccumulator, ClipMetadata, ClipReport, RegionMask, StepTimings, compare_i420_parity,
    percentile,
};
use calling::effects::EffectsStage;
#[cfg(target_os = "linux")]
use calling::gpu_effects::GpuEffects;
use calling::mask::Mask;
use calling::matte::{Planes, refine, tighten_edges};
use calling::motion::{LumaGrid, propagate};
use calling::segmentation::FixedSegmenter;
use calling::segmentation::model::{MEDIAPIPE, ModelSpec, PP_HUMANSEG};
use calling::segmentation::runtime::{Device, gpu_available};
use calling::segmentation::vision::has_person;
#[cfg(target_os = "macos")]
use calling::segmentation::vision::{FixedVision, Quality};
use calling::video_quality::VideoQuality;
use libwebrtc::native::yuv_helper::i420_to_abgr;
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

const FRAME_INTERVAL: Duration = Duration::from_millis(33);

enum Mode {
    Legacy {
        out_dir: PathBuf,
        seconds: u64,
        picture: Option<PathBuf>,
        every: usize,
        raw_dir: Option<PathBuf>,
    },
    Record {
        clip_dir: PathBuf,
        seconds: u64,
        every: usize,
        camera: Option<String>,
    },
    Replay {
        target: PathBuf,
        out_dir: Option<PathBuf>,
        model: String,
        device: String,
        picture: Option<PathBuf>,
        latency_ms: u64,
        stride: Option<u64>,
        realtime: bool,
        use_gpu: bool,
        save_frames: bool,
        json_path: Option<PathBuf>,
    },
}

fn parse_args() -> Mode {
    let mut args = std::env::args().skip(1).peekable();
    let first = args
        .next()
        .expect("usage: effect_frames <out_dir> | --record <clip_dir> | --replay <clip_or_dir>");
    match first.as_str() {
        "--record" => {
            let clip_dir = PathBuf::from(args.next().expect("--record requires <clip_dir>"));
            let mut seconds = 10u64;
            let mut every = 1usize;
            let mut camera = None;
            while let Some(flag) = args.next() {
                let value = args.next().expect("flag value");
                match flag.as_str() {
                    "--seconds" => seconds = value.parse().expect("seconds"),
                    "--every" => every = value.parse().expect("every"),
                    "--camera" => camera = Some(value),
                    other => panic!("unknown flag {other}"),
                }
            }
            Mode::Record {
                clip_dir,
                seconds,
                every,
                camera,
            }
        }
        "--replay" => {
            let target = PathBuf::from(args.next().expect("--replay requires <clip_or_dir>"));
            let mut out_dir = None;
            if let Some(next) = args.peek()
                && !next.starts_with('-')
            {
                out_dir = Some(PathBuf::from(args.next().expect("out_dir")));
            }
            let mut model = "baseline".to_owned();
            let mut device = "auto".to_owned();
            let mut picture = None;
            let mut latency_ms = 0u64;
            let mut stride = None;
            let mut realtime = true;
            let mut use_gpu = true;
            let mut save_frames = false;
            let mut json_path = None;
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--no-realtime" => realtime = false,
                    "--no-gpu" => use_gpu = false,
                    "--save-frames" => save_frames = true,
                    "--model" => model = args.next().expect("--model value"),
                    "--device" => device = args.next().expect("--device value"),
                    "--picture" => {
                        picture = Some(PathBuf::from(args.next().expect("--picture value")))
                    }
                    "--latency-ms" => {
                        latency_ms = args
                            .next()
                            .expect("--latency-ms value")
                            .parse()
                            .expect("latency-ms")
                    }
                    "--stride" => {
                        let parsed: u64 = args
                            .next()
                            .expect("--stride value")
                            .parse()
                            .expect("stride");
                        assert!((1..=3).contains(&parsed), "--stride must be 1, 2, or 3");
                        stride = Some(parsed);
                    }
                    "--json" => json_path = Some(PathBuf::from(args.next().expect("--json value"))),
                    other => panic!("unknown flag {other}"),
                }
            }
            Mode::Replay {
                target,
                out_dir,
                model,
                device,
                picture,
                latency_ms,
                stride,
                realtime,
                use_gpu,
                save_frames,
                json_path,
            }
        }
        other => {
            let mut seconds = 5u64;
            let mut picture = None;
            let mut every = 3usize;
            let mut raw_dir = None;
            while let Some(flag) = args.next() {
                let value = args.next().expect("flag value");
                match flag.as_str() {
                    "--seconds" => seconds = value.parse().expect("seconds"),
                    "--picture" => picture = Some(PathBuf::from(value)),
                    "--every" => every = value.parse().expect("every"),
                    "--raw" => raw_dir = Some(PathBuf::from(value)),
                    other => panic!("unknown flag {other}"),
                }
            }
            Mode::Legacy {
                out_dir: PathBuf::from(other),
                seconds,
                picture,
                every,
                raw_dir,
            }
        }
    }
}

fn copy_of(buffer: &I420Buffer) -> I420Buffer {
    let mut copy = I420Buffer::new(buffer.width(), buffer.height());
    let (source_y, source_u, source_v) = buffer.data();
    let (strides_source, strides_copy) = (buffer.strides(), copy.strides());
    let (target_y, target_u, target_v) = copy.data_mut();
    let rows = |source: &[u8],
                source_stride: u32,
                target: &mut [u8],
                target_stride: u32,
                width: u32,
                height: u32| {
        for row in 0..height as usize {
            target[row * target_stride as usize..][..width as usize]
                .copy_from_slice(&source[row * source_stride as usize..][..width as usize]);
        }
    };
    let (width, height) = (buffer.width(), buffer.height());
    let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
    rows(
        source_y,
        strides_source.0,
        target_y,
        strides_copy.0,
        width,
        height,
    );
    rows(
        source_u,
        strides_source.1,
        target_u,
        strides_copy.1,
        chroma_width,
        chroma_height,
    );
    rows(
        source_v,
        strides_source.2,
        target_v,
        strides_copy.2,
        chroma_width,
        chroma_height,
    );
    copy
}

fn rgba_of(buffer: &I420Buffer) -> Vec<u8> {
    let (width, height) = (buffer.width(), buffer.height());
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data();
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    i420_to_abgr(
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        &mut rgba,
        width * 4,
        width as i32,
        height as i32,
    );
    rgba
}

fn save(path: &Path, buffer: &I420Buffer) {
    image::RgbaImage::from_raw(buffer.width(), buffer.height(), rgba_of(buffer))
        .expect("frame size")
        .save(path)
        .expect("png written");
}

fn camera_named(part: &str) -> DeviceChoice {
    let cameras = list_cameras();
    let wanted = part.to_lowercase();
    match cameras
        .iter()
        .find(|camera| camera.name.to_lowercase().contains(&wanted))
    {
        Some(camera) => DeviceChoice::Device(camera.key.clone()),
        None => {
            let names: Vec<_> = cameras.iter().map(|camera| &camera.name).collect();
            panic!("no camera named {part:?}, found {names:?}")
        }
    }
}

fn record_with_timestamps(
    camera: &DeviceChoice,
    seconds: u64,
    every: usize,
) -> Vec<(u64, I420Buffer)> {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let delivered = frames.clone();
    let started: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let start_ref = started.clone();
    let mut seen = 0usize;
    let capture = start_camera(
        camera,
        VideoQuality::Auto,
        Arc::new(BlurSettings::default()),
        CameraCaptureStats::new(),
        |label| println!("camera opened: {label}"),
        move |buffer| {
            if seen.is_multiple_of(every) {
                let now = Instant::now();
                let ts_ms = {
                    let mut slot = start_ref.lock().expect("start");
                    let origin = *slot.get_or_insert(now);
                    now.duration_since(origin).as_millis() as u64
                };
                delivered
                    .lock()
                    .expect("frames")
                    .push((ts_ms, copy_of(&buffer)));
            }
            seen += 1;
        },
        |reason| eprintln!("camera failed: {reason}"),
        |_| {},
    )
    .expect("camera");
    std::thread::sleep(Duration::from_secs(seconds));
    drop(capture);
    std::mem::take(&mut *frames.lock().expect("frames"))
}

fn numeric_stem_key(path: &Path) -> (Option<u64>, String) {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let digits: String = name.chars().filter(char::is_ascii_digit).collect();
    (digits.parse::<u64>().ok(), name)
}

fn raw_frame_paths(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("raw_") && name.ends_with(".png"))
        })
        .collect();
    paths.sort_by_key(|path| numeric_stem_key(path));
    paths
}

fn load_raw(directory: &Path) -> Vec<I420Buffer> {
    raw_frame_paths(directory)
        .iter()
        .map(|path| {
            let rgba = image::open(path).expect("raw png").to_rgba8();
            let (width, height) = rgba.dimensions();
            calling::camera::i420_from_rgba(&rgba.into_raw(), width, height)
        })
        .collect()
}

fn discover_clips(target: &Path) -> Vec<PathBuf> {
    if !raw_frame_paths(target).is_empty() {
        return vec![target.to_path_buf()];
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(target)
        .expect("replay dir")
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_dir() && !raw_frame_paths(path).is_empty())
        .collect();
    dirs.sort();
    dirs
}

fn load_region_png(path: &Path) -> Option<RegionMask> {
    if !path.exists() {
        return None;
    }
    let gray = image::open(path).ok()?.to_luma8();
    let (width, height) = gray.dimensions();
    let inside = gray.as_raw().iter().map(|&v| v > 127).collect();
    Some(RegionMask::Bitmap {
        width: width as usize,
        height: height as usize,
        inside,
    })
}

fn load_clip_metadata(clip_dir: &Path) -> ClipMetadata {
    let path = clip_dir.join("clip.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        serde_json::from_str(&text).unwrap_or_else(|error| {
            panic!("invalid {}: {error}", path.display());
        })
    } else {
        ClipMetadata::default()
    }
}

fn picture(path: Option<&Path>) -> Arc<BackgroundPicture> {
    match path {
        Some(path) => Arc::new(BackgroundPicture::load(path).expect("picture")),
        None => {
            let (width, height) = (64usize, 36usize);
            let rgb = (0..width * height).flat_map(|_| [11u8, 32, 48]);
            Arc::new(BackgroundPicture::from_rgb(rgb.collect(), width, height).expect("picture"))
        }
    }
}

/// What computes the masks of one replay, always alone: no step-down, no fallback.
#[derive(Clone, Copy)]
enum Source {
    Model(ModelSpec, Device),
    #[cfg(target_os = "macos")]
    Vision(Quality),
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Model(spec, _) => spec.name,
            #[cfg(target_os = "macos")]
            Source::Vision(quality) => quality.name(),
        }
    }

    fn accelerated(self) -> bool {
        match self {
            Source::Model(spec, device) => spec.name != MEDIAPIPE.name && device == Device::Gpu,
            #[cfg(target_os = "macos")]
            Source::Vision(_) => true,
        }
    }

    fn load(self) -> Box<dyn MaskInference> {
        match self {
            Source::Model(spec, device) => {
                Box::new(FixedSegmenter::new(spec, device).unwrap_or_else(|error| {
                    panic!("failed to load {} on {device:?}: {error}", spec.name)
                }))
            }
            #[cfg(target_os = "macos")]
            Source::Vision(quality) => Box::new(FixedVision(quality)),
        }
    }
}

fn selected_sources(flag: &str, device_flag: &str) -> Vec<Source> {
    let model = |spec| Source::Model(spec, device_for(spec, device_flag));
    match flag {
        "baseline" => vec![model(MEDIAPIPE), model(PP_HUMANSEG)],
        "all" => vec![
            model(MEDIAPIPE),
            model(PP_HUMANSEG),
            #[cfg(target_os = "macos")]
            Source::Vision(Quality::Balanced),
            #[cfg(target_os = "macos")]
            Source::Vision(Quality::Fast),
        ],
        "pp-humanseg" => vec![model(PP_HUMANSEG)],
        "mediapipe" | "mediapipe-256x144" => vec![model(MEDIAPIPE)],
        #[cfg(target_os = "macos")]
        "vision-balanced" => vec![Source::Vision(Quality::Balanced)],
        #[cfg(target_os = "macos")]
        "vision-fast" => vec![Source::Vision(Quality::Fast)],
        other => panic!("unknown --model {other}"),
    }
}

fn device_for(spec: ModelSpec, flag: &str) -> Device {
    match flag {
        "auto" => {
            if spec.name == MEDIAPIPE.name {
                Device::Cpu { threads: 1 }
            } else if gpu_available() {
                Device::Gpu
            } else {
                Device::Cpu { threads: 4 }
            }
        }
        "cpu" => Device::Cpu {
            threads: if spec.name == MEDIAPIPE.name { 1 } else { 4 },
        },
        "gpu" => Device::Gpu,
        other => panic!("unknown --device {other}"),
    }
}

#[derive(Default)]
struct MaskLog {
    /// The mask before the clip starts. Vision loads its model in it, ours are loaded already.
    warm_up: Duration,
    times: Vec<Duration>,
    without_person: usize,
}

struct TimedInference {
    inner: Box<dyn MaskInference>,
    model_name: &'static str,
    accelerated: bool,
    min_latency: Duration,
    errors: Arc<AtomicU64>,
    log: Arc<Mutex<MaskLog>>,
}

impl MaskInference for TimedInference {
    fn infer(&mut self, frame: I420Buffer) -> calling::Result<Mask> {
        let started = Instant::now();
        let result = self.inner.infer(frame);
        if let Ok(mask) = &result {
            let mut log = self.log.lock().expect("mask log");
            log.times.push(started.elapsed());
            log.without_person += usize::from(!has_person(mask));
        }
        if let Some(remaining) = self.min_latency.checked_sub(started.elapsed())
            && !remaining.is_zero()
        {
            std::thread::sleep(remaining);
        }
        if result.is_err() {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    fn accelerated(&self) -> bool {
        self.accelerated
    }

    fn model(&self) -> &'static str {
        self.model_name
    }
}

fn effective_latency_and_accelerated(
    source: Source,
    latency_ms: u64,
    stride: Option<u64>,
) -> (Duration, bool) {
    match stride {
        Some(1) => (Duration::from_millis(latency_ms), true),
        Some(2) => (Duration::from_millis(latency_ms.max(25)), false),
        Some(3) => (Duration::from_millis(latency_ms.max(50)), false),
        Some(_) => unreachable!("validated 1..=3"),
        None => (Duration::from_millis(latency_ms), source.accelerated()),
    }
}

#[allow(clippy::too_many_arguments)]
fn replay_clip(
    clip_dir: &Path,
    source: Source,
    picture_planes: Option<&PicturePlanes>,
    latency_ms: u64,
    stride: Option<u64>,
    realtime: bool,
    use_gpu: bool,
    save_dir: Option<&Path>,
) -> (ClipReport, MaskLog) {
    let clip_name = clip_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("clip")
        .to_owned();
    let frames = load_raw(clip_dir);
    let metadata = load_clip_metadata(clip_dir);
    let timestamps: Vec<u64> = (0..frames.len())
        .map(|i| {
            metadata
                .timestamps_ms
                .get(i)
                .copied()
                .unwrap_or(i as u64 * FRAME_INTERVAL.as_millis() as u64)
        })
        .collect();
    let torso_region = load_region_png(&clip_dir.join("torso_region.png"))
        .or_else(|| metadata.torso.map(RegionMask::Box));
    let person_region = load_region_png(&clip_dir.join("person_region.png"))
        .or_else(|| metadata.person.map(RegionMask::Box));

    let errors = Arc::new(AtomicU64::new(0));
    let (min_latency, accelerated) = effective_latency_and_accelerated(source, latency_ms, stride);
    let mut inner = source.load();
    let warm_up_t0 = Instant::now();
    if let Err(error) = inner.infer(copy_of(&frames[0])) {
        eprintln!("warm-up of {} on {clip_name}: {error}", source.name());
        errors.fetch_add(1, Ordering::Relaxed);
    }
    let log = Arc::new(Mutex::new(MaskLog {
        warm_up: warm_up_t0.elapsed(),
        ..MaskLog::default()
    }));
    let mut masks = MaskSource::with_inference(TimedInference {
        inner,
        model_name: source.name(),
        accelerated,
        min_latency,
        errors: errors.clone(),
        log: log.clone(),
    });

    #[cfg(target_os = "linux")]
    let mut gpu = if use_gpu {
        GpuEffects::new().ok()
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let _ = use_gpu;

    if let Some(dir) = save_dir {
        std::fs::create_dir_all(dir).expect("save dir");
    }

    let mut accumulator =
        ClipAccumulator::new(&clip_name, source.name(), torso_region, person_region);
    let mut saw_valid_mask = false;
    let replay_start = Instant::now();

    for (index, (frame, &ts)) in frames.iter().zip(&timestamps).enumerate() {
        if realtime {
            let target_time = replay_start + Duration::from_millis(ts);
            if let Some(wait) = target_time.checked_duration_since(Instant::now()) {
                std::thread::sleep(wait);
            }
        }
        let fresh = masks.refresh_at(Duration::from_millis(ts), || copy_of(frame));
        // Wait briefly for the very first mask so offline replay measures steady-state frames.
        if !saw_valid_mask && masks.mask().is_empty() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while masks.mask().is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
                let _ = masks.refresh_at(Duration::from_millis(ts), || copy_of(frame));
            }
        }
        if masks.mask().is_empty() {
            if saw_valid_mask && fresh {
                accumulator.record_cleared_mask(ts, masks.age());
            }
            continue;
        }
        saw_valid_mask = true;

        let prop_t0 = Instant::now();
        let mut shown = if masks.is_current() {
            masks.mask().clone()
        } else {
            propagate(masks.mask(), masks.reference(), &LumaGrid::of(frame))
        };
        tighten_edges(&mut shown);
        let propagate_ms = prop_t0.elapsed().as_secs_f64() * 1000.0;

        let ref_t0 = Instant::now();
        let matte = refine(&shown, Planes::of(frame));
        let refine_ms = ref_t0.elapsed().as_secs_f64() * 1000.0;

        let backdrop = picture_planes.map_or(Backdrop::Blur, Backdrop::Picture);
        let comp_t0 = Instant::now();
        let mut cpu_frame = copy_of(frame);
        composite(&mut cpu_frame, &matte, backdrop);
        let composite_ms = comp_t0.elapsed().as_secs_f64() * 1000.0;

        #[cfg(target_os = "linux")]
        let (gpu_compose_ms, gpu_parity) = match gpu.as_mut() {
            Some(effects) => {
                let mut gpu_frame = copy_of(frame);
                let gpu_t0 = Instant::now();
                match effects.compose(&mut gpu_frame, &shown, picture_planes) {
                    Ok(()) => {
                        let elapsed_ms = gpu_t0.elapsed().as_secs_f64() * 1000.0;
                        let parity = compare_i420_parity(&cpu_frame, &gpu_frame);
                        (Some(elapsed_ms), Some(parity))
                    }
                    Err(error) => {
                        eprintln!("gpu compose skipped on {clip_name}/{index}: {error}");
                        (None, None)
                    }
                }
            }
            None => (None, None),
        };
        #[cfg(not(target_os = "linux"))]
        let (gpu_compose_ms, gpu_parity): (Option<f64>, Option<(u8, usize, usize)>) = (None, None);

        if let Some(dir) = save_dir {
            save(&dir.join(format!("effect_{index:04}.png")), &cpu_frame);
        }

        let timings = StepTimings {
            inference_ms: masks.inference().as_secs_f64() * 1000.0,
            propagate_ms,
            refine_ms,
            composite_ms,
            gpu_compose_ms,
        };
        accumulator.record_frame(
            ts,
            &matte.alpha,
            matte.width,
            matte.height,
            masks.age(),
            timings,
            gpu_parity,
        );
    }

    // Waits for the mask that is still being computed, so it counts too.
    drop(masks);
    let report = accumulator.finish(errors.load(Ordering::Relaxed));
    let log = std::mem::take(&mut *log.lock().expect("mask log"));
    (report, log)
}

fn print_mask_times(reports: &[ClipReport], logs: &[MaskLog]) {
    println!(
        "\n| Clip | Model | Masks | Without a person | Warm-up ms | p50 ms | p95 ms | Max ms |"
    );
    println!("|---|---|---:|---:|---:|---:|---:|---:|");
    for (report, log) in reports.iter().zip(logs) {
        let ms = |time: &Duration| time.as_secs_f64() * 1000.0;
        let mut times: Vec<f64> = log.times.iter().map(ms).collect();
        times.sort_by(f64::total_cmp);
        println!(
            "| {} | {} | {} | {} | {:.1} | {:.1} | {:.1} | {:.1} |",
            report.clip,
            report.model,
            times.len(),
            log.without_person,
            ms(&log.warm_up),
            percentile(&times, 50.0),
            percentile(&times, 95.0),
            times.last().copied().unwrap_or(0.0),
        );
    }
}

fn print_reports(reports: &[ClipReport]) {
    println!(
        "| Clip | Model | Frames | IoU p1 | IoU p5 | Dropouts | Rec ms (avg/max) | Torso <90% | Halo avg | Age avg/max | Err/Clr | Infer ms | Prop ms | Refine ms | Comp ms | GPU ms | Parity |"
    );
    println!("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    for r in reports {
        let torso = r
            .torso_below_90_share
            .map_or("-".to_owned(), |v| format!("{:.1}%", v * 100.0));
        let halo = r.halo_mean.map_or("-".to_owned(), |v| format!("{:.4}", v));
        let gpu_ms = r
            .timings_mean
            .gpu_compose_ms
            .map_or("-".to_owned(), |v| format!("{:.2}", v));
        let parity = r.gpu_parity.map_or("-".to_owned(), |p| {
            format!(
                "{} (max={}, >1={:.3}%)",
                if p.passed { "OK" } else { "FAIL" },
                p.max_sample_diff,
                p.samples_over_one_pct
            )
        });
        println!(
            "| {} | {} | {}/{} | {:.3} | {:.3} | {} | {:.0}/{} | {} | {} | {:.1}/{} | {}/{} | {:.2} | {:.2} | {:.2} | {:.2} | {} | {} |",
            r.clip,
            r.model,
            r.valid_frames,
            r.frames,
            r.consecutive_iou_p1,
            r.consecutive_iou_p5,
            r.dropout_count,
            r.dropout_recovery_ms_mean,
            r.dropout_recovery_ms_max,
            torso,
            halo,
            r.mask_age_mean,
            r.mask_age_max,
            r.inference_errors,
            r.cleared_mask_frames,
            r.timings_mean.inference_ms,
            r.timings_mean.propagate_ms,
            r.timings_mean.refine_ms,
            r.timings_mean.composite_ms,
            gpu_ms,
            parity,
        );
    }
}

fn run_record(clip_dir: &Path, seconds: u64, every: usize, camera: Option<&str>) {
    let camera = camera.map_or(DeviceChoice::SystemDefault, camera_named);
    std::fs::create_dir_all(clip_dir).expect("clip dir");
    let frames = record_with_timestamps(&camera, seconds, every);
    let mut timestamps_ms = Vec::with_capacity(frames.len());
    for (index, (ts_ms, frame)) in frames.iter().enumerate() {
        save(&clip_dir.join(format!("raw_{index:04}.png")), frame);
        timestamps_ms.push(*ts_ms);
    }
    let metadata = ClipMetadata {
        timestamps_ms,
        torso: None,
        person: None,
    };
    let json = serde_json::to_string_pretty(&metadata).expect("serialize metadata");
    std::fs::write(clip_dir.join("clip.json"), json).expect("write clip.json");
    println!(
        "recorded {} frames with timestamps to {}",
        frames.len(),
        clip_dir.display()
    );
}

#[allow(clippy::too_many_arguments)]
fn run_replay(
    target: &Path,
    out_dir: Option<&Path>,
    model_flag: &str,
    device_flag: &str,
    picture_path: Option<&Path>,
    latency_ms: u64,
    stride: Option<u64>,
    realtime: bool,
    use_gpu: bool,
    save_frames: bool,
    json_path: Option<&Path>,
) {
    let clips = discover_clips(target);
    assert!(!clips.is_empty(), "no clips found in {}", target.display());
    let sources = selected_sources(model_flag, device_flag);
    let pic = picture_path.map(|path| Arc::new(BackgroundPicture::load(path).expect("picture")));
    let mut reports = Vec::new();
    let mut logs = Vec::new();
    for clip_dir in &clips {
        let first_frame = load_raw(clip_dir).into_iter().next().expect("frame");
        let (width, height) = (first_frame.width() as usize, first_frame.height() as usize);
        let pic_planes = pic
            .as_ref()
            .map(|p| PicturePlanes::new(&p.covering(width, height), width, height));
        let clip_name = clip_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("clip");
        for &source in &sources {
            let save_dir = if save_frames {
                out_dir.map(|base| base.join(clip_name).join(source.name()))
            } else {
                None
            };
            let (report, log) = replay_clip(
                clip_dir,
                source,
                pic_planes.as_ref(),
                latency_ms,
                stride,
                realtime,
                use_gpu,
                save_dir.as_deref(),
            );
            reports.push(report);
            logs.push(log);
        }
    }
    print_reports(&reports);
    print_mask_times(&reports, &logs);
    let target_json = json_path
        .map(PathBuf::from)
        .or_else(|| out_dir.map(|dir| dir.join("report.json")));
    if let Some(path) = target_json {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("report parent");
        }
        let json = serde_json::to_string_pretty(&reports).expect("serialize reports");
        std::fs::write(&path, json).expect("write report json");
        println!("\nwrote JSON report to {}", path.display());
    }
}

fn run_legacy(
    out_dir: &Path,
    seconds: u64,
    picture_path: Option<&Path>,
    every: usize,
    raw_dir: Option<&Path>,
) {
    std::fs::create_dir_all(out_dir).expect("out dir");
    let frames: Vec<I420Buffer> = match raw_dir {
        Some(directory) => load_raw(directory),
        None => record_with_timestamps(&DeviceChoice::SystemDefault, seconds, every)
            .into_iter()
            .map(|(_, frame)| frame)
            .collect(),
    };
    println!("recorded {} frames", frames.len());

    let device = if gpu_available() {
        Device::Gpu
    } else {
        Device::Cpu { threads: 4 }
    };
    let mut model = FixedSegmenter::new(PP_HUMANSEG, device)
        .or_else(|_| FixedSegmenter::new(MEDIAPIPE, Device::Cpu { threads: 4 }))
        .expect("model");
    let settings = Arc::new(BlurSettings::default());
    settings.set_enabled(true);
    settings.set_picture(Some(picture(picture_path)));
    let mut stage = EffectsStage::new(settings);

    for (index, frame) in frames.iter().enumerate() {
        save(&out_dir.join(format!("raw_{index:03}.png")), frame);
        let mask = model.infer(copy_of(frame)).expect("mask");
        let gray: Vec<u8> = mask
            .values
            .iter()
            .map(|value| (value.clamp(0., 1.) * 255.) as u8)
            .collect();
        image::GrayImage::from_raw(mask.width as u32, mask.height as u32, gray)
            .expect("mask size")
            .save(out_dir.join(format!("mask_{index:03}.png")))
            .expect("mask written");
        for _ in 0..every {
            std::thread::sleep(FRAME_INTERVAL);
        }
        let composed = stage.apply_i420(copy_of(frame));
        save(&out_dir.join(format!("effect_{index:03}.png")), &composed);
    }
    println!("written to {}", out_dir.display());
}

fn main() {
    match parse_args() {
        Mode::Legacy {
            out_dir,
            seconds,
            picture,
            every,
            raw_dir,
        } => run_legacy(
            &out_dir,
            seconds,
            picture.as_deref(),
            every,
            raw_dir.as_deref(),
        ),
        Mode::Record {
            clip_dir,
            seconds,
            every,
            camera,
        } => run_record(&clip_dir, seconds, every, camera.as_deref()),
        Mode::Replay {
            target,
            out_dir,
            model,
            device,
            picture,
            latency_ms,
            stride,
            realtime,
            use_gpu,
            save_frames,
            json_path,
        } => run_replay(
            &target,
            out_dir.as_deref(),
            &model,
            &device,
            picture.as_deref(),
            latency_ms,
            stride,
            realtime,
            use_gpu,
            save_frames,
            json_path.as_deref(),
        ),
    }
}
