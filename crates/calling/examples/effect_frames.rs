//! Records a few seconds of raw camera frames, then runs them through the call's background effect offline.
//! Writes `raw_NNN.png`, `mask_NNN.png` (one model run on that frame) and `effect_NNN.png` (the call pipeline).
//! Usage: effect_frames <out_dir> [--seconds 5] [--picture <png or jpg>] [--every 3]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use calling::background::BackgroundPicture;
use calling::blur::{BlurSettings, MaskInference};
use calling::camera::{CameraCaptureStats, start_camera};
use calling::devices::DeviceChoice;
use calling::effects::EffectsStage;
use calling::segmentation::FixedSegmenter;
use calling::segmentation::model::{MEDIAPIPE, MODNET_LARGE};
use calling::segmentation::runtime::{Device, gpu_available};
use calling::video_quality::VideoQuality;
use libwebrtc::native::yuv_helper::i420_to_abgr;
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

const FRAME_INTERVAL: Duration = Duration::from_millis(33);

struct Options {
    out_dir: PathBuf,
    seconds: u64,
    picture: Option<PathBuf>,
    every: usize,
    raw_dir: Option<PathBuf>,
}

fn options() -> Options {
    let mut arguments = std::env::args().skip(1);
    let mut options = Options {
        out_dir: PathBuf::from(arguments.next().expect("usage: effect_frames <out_dir>")),
        seconds: 5,
        picture: None,
        every: 3,
        raw_dir: None,
    };
    while let Some(flag) = arguments.next() {
        let value = arguments.next().expect("flag value");
        match flag.as_str() {
            "--seconds" => options.seconds = value.parse().expect("seconds"),
            "--picture" => options.picture = Some(PathBuf::from(value)),
            "--every" => options.every = value.parse().expect("every"),
            "--raw" => options.raw_dir = Some(PathBuf::from(value)),
            other => panic!("unknown flag {other}"),
        }
    }
    options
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

fn record(seconds: u64, every: usize) -> Vec<I420Buffer> {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let delivered = frames.clone();
    let mut seen = 0usize;
    let capture = start_camera(
        &DeviceChoice::SystemDefault,
        VideoQuality::Auto,
        Arc::new(BlurSettings::default()),
        CameraCaptureStats::new(),
        |label| println!("camera opened: {label}"),
        move |buffer| {
            if seen.is_multiple_of(every) {
                delivered.lock().expect("frames").push(copy_of(&buffer));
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

fn load_raw(directory: &Path) -> Vec<I420Buffer> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(directory)
        .expect("raw dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("raw_"))
        })
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let rgba = image::open(path).expect("raw png").to_rgba8();
            let (width, height) = rgba.dimensions();
            calling::camera::i420_from_rgba(&rgba.into_raw(), width, height)
        })
        .collect()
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

fn main() {
    let options = options();
    std::fs::create_dir_all(&options.out_dir).expect("out dir");
    let frames = match &options.raw_dir {
        Some(directory) => load_raw(directory),
        None => record(options.seconds, options.every),
    };
    println!("recorded {} frames", frames.len());

    let device = if gpu_available() {
        Device::Gpu
    } else {
        Device::Cpu { threads: 4 }
    };
    let mut model = FixedSegmenter::new(MODNET_LARGE, device)
        .or_else(|_| FixedSegmenter::new(MEDIAPIPE, Device::Cpu { threads: 4 }))
        .expect("model");
    let settings = Arc::new(BlurSettings::default());
    settings.set_enabled(true);
    settings.set_picture(Some(picture(options.picture.as_deref())));
    let mut stage = EffectsStage::new(settings);

    for (index, frame) in frames.iter().enumerate() {
        save(&options.out_dir.join(format!("raw_{index:03}.png")), frame);
        let mask = model.infer(copy_of(frame)).expect("mask");
        let gray: Vec<u8> = mask
            .values
            .iter()
            .map(|value| (value.clamp(0., 1.) * 255.) as u8)
            .collect();
        image::GrayImage::from_raw(mask.width as u32, mask.height as u32, gray)
            .expect("mask size")
            .save(options.out_dir.join(format!("mask_{index:03}.png")))
            .expect("mask written");
        for _ in 0..options.every {
            std::thread::sleep(FRAME_INTERVAL);
        }
        let composed = stage.apply_i420(copy_of(frame));
        save(
            &options.out_dir.join(format!("effect_{index:03}.png")),
            &composed,
        );
    }
    println!("written to {}", options.out_dir.display());
}
