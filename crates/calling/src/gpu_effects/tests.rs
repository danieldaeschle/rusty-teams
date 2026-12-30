//! The GPU path against the CPU path on the same frames. Skipped without a usable GPU, unless
//! `CALLING_GPU_REQUIRED=1` makes that a failure.

use super::*;
use crate::composite::{Backdrop, composite};
use crate::matte::refine;

// Not a multiple of the background cell's height, so partial bottom cells and an odd chroma row
// are covered; `odd_widths_match_cpu` covers the right edge.
const WIDTH: usize = 648;
const HEIGHT: usize = 362;

/// Serializes GPU hardware tests in this module so sibling test threads do not contend on
/// `Shared::in_flight` and trigger `GpuError::Busy` against each other.
static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

struct TestGpu {
    effects: GpuEffects,
    _lock: MutexGuard<'static, ()>,
}

impl std::ops::Deref for TestGpu {
    type Target = GpuEffects;

    fn deref(&self) -> &Self::Target {
        &self.effects
    }
}

impl std::ops::DerefMut for TestGpu {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.effects
    }
}

fn gpu() -> Option<TestGpu> {
    let lock = GPU_TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    match GpuEffects::new() {
        Ok(effects) => Some(TestGpu {
            effects,
            _lock: lock,
        }),
        Err(error) => {
            assert!(
                std::env::var("CALLING_GPU_REQUIRED").ok().as_deref() != Some("1"),
                "CALLING_GPU_REQUIRED=1 but {error}"
            );
            eprintln!("skipped: {error}");
            None
        }
    }
}

fn frame() -> I420Buffer {
    painted(I420Buffer::new(WIDTH as u32, HEIGHT as u32))
}

/// A textured background and a person-shaped ellipse with a different colour. Row padding is
/// set too, so two frames painted alike are equal byte for byte.
fn painted(mut buffer: I420Buffer) -> I420Buffer {
    let (width, height) = (buffer.width() as usize, buffer.height() as usize);
    let (luma_stride, blue_stride, red_stride) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    for plane in [&mut *plane_y, &mut *plane_u, &mut *plane_v] {
        plane.fill(7);
    }
    let inside = |column: usize, row: usize| {
        let x = (column as f32 / width as f32 - 0.5) / 0.22;
        let y = (row as f32 / height as f32 - 0.6) / 0.45;
        x * x + y * y < 1.
    };
    for row in 0..height {
        for column in 0..width {
            plane_y[row * luma_stride as usize + column] = if inside(column, row) {
                170 + ((column * 7 + row * 3) % 40) as u8
            } else {
                40 + ((column / 9 + row / 5) % 2) as u8 * 60 + (column % 13) as u8
            };
        }
    }
    for row in 0..height.div_ceil(2) {
        for column in 0..width.div_ceil(2) {
            let person = inside(column * 2, row * 2);
            plane_u[row * blue_stride as usize + column] = if person { 110 } else { 140 };
            plane_v[row * red_stride as usize + column] = if person { 150 } else { 120 };
        }
    }
    buffer
}

/// The segmenter's view of the same ellipse: coarse and soft at the edge.
fn mask() -> Mask {
    Mask::from_fn(256, 144, |x, y| {
        let (x, y) = ((x - 0.5) / 0.22, (y - 0.6) / 0.45);
        let distance = (x * x + y * y).sqrt();
        ((1.08 - distance) / 0.16).clamp(0., 1.)
    })
}

fn picture() -> PicturePlanes {
    picture_of(WIDTH, HEIGHT)
}

fn picture_of(width: usize, height: usize) -> PicturePlanes {
    let rgb: Vec<u8> = (0..width * height)
        .flat_map(|index| {
            let (column, row) = (index % width, index / width);
            [
                (column % 256) as u8,
                (row % 256) as u8,
                ((column + row) / 5 % 256) as u8,
            ]
        })
        .collect();
    PicturePlanes::new(&rgb, width, height)
}

/// The GPU's floating point may round a sample the other way; nothing more.
fn assert_close(cpu: &I420Buffer, gpu: &I420Buffer) {
    let (cpu_planes, gpu_planes) = (cpu.data(), gpu.data());
    for (name, cpu, gpu) in [
        ("luma", cpu_planes.0, gpu_planes.0),
        ("blue", cpu_planes.1, gpu_planes.1),
        ("red", cpu_planes.2, gpu_planes.2),
    ] {
        let differences: Vec<u8> = cpu.iter().zip(gpu).map(|(a, b)| a.abs_diff(*b)).collect();
        let largest = differences.iter().copied().max().unwrap_or(0);
        let off_by_more_than_one = differences.iter().filter(|&&d| d > 1).count();
        assert!(
            largest <= 3 && off_by_more_than_one * 1000 <= differences.len(),
            "{name}: largest difference {largest}, {off_by_more_than_one} samples off by more than 1"
        );
    }
}

fn check<'a>(mask: Mask, backdrop: impl Into<Backdrop<'a>>) {
    check_on(frame, mask, backdrop);
}

fn check_on<'a>(frame: impl Fn() -> I420Buffer, mask: Mask, backdrop: impl Into<Backdrop<'a>>) {
    let backdrop = backdrop.into();
    let Some(mut effects) = gpu() else {
        return;
    };
    let mut cpu = frame();
    let matte = refine(&mask, Planes::of(&cpu));
    composite(&mut cpu, &matte, backdrop);
    let mut gpu = frame();
    effects
        .compose(&mut gpu, &mask, backdrop)
        .expect("GPU compose");
    assert_close(&cpu, &gpu);
    // A second frame reuses every buffer.
    let mut again = frame();
    effects
        .compose(&mut again, &mask, backdrop)
        .expect("GPU compose again");
    assert_close(&cpu, &again);
}

#[test]
fn light_blur_matches_cpu() {
    check(mask(), Backdrop::LightBlur);
}

#[test]
fn blur_matches_cpu() {
    check(mask(), None);
}

#[test]
fn blur_of_a_matting_model_matches_cpu() {
    check(mask().into_matte(), None);
}

#[test]
fn picture_matches_cpu() {
    check(mask(), Some(&picture()));
}

#[test]
fn picture_of_a_matting_model_matches_cpu() {
    check(mask().into_matte(), Some(&picture()));
}

#[test]
fn changing_the_picture_uploads_it_again() {
    let Some(mut effects) = gpu() else {
        return;
    };
    let (first, second) = (picture(), picture());
    effects
        .compose(&mut frame(), &mask(), Some(&first))
        .expect("first picture");
    let mut cpu = frame();
    let matte = refine(&mask(), Planes::of(&cpu));
    composite(&mut cpu, &matte, Backdrop::Picture(&second));
    let mut gpu = frame();
    effects
        .compose(&mut gpu, &mask(), Some(&second))
        .expect("second picture");
    assert_close(&cpu, &gpu);
}

#[test]
fn unaligned_strides_are_left_to_the_cpu() {
    let Some(mut effects) = gpu() else {
        return;
    };
    let mut buffer = I420Buffer::new(642, 360);
    assert!(matches!(
        effects.compose(&mut buffer, &mask(), None),
        Err(GpuError::Layout)
    ));
}

#[test]
fn camera_starts_share_one_device() {
    let Some(first) = gpu() else {
        return;
    };
    let second = GpuEffects::new().expect("second camera start");
    assert!(Arc::ptr_eq(&first.gpu, &second.gpu));
}

/// Strides padded to whole words, as cameras deliver them: the right edge has partial cells,
/// one-sample chroma cells (642) and an odd width the halved matte clamps (643).
#[test]
fn odd_widths_match_cpu() {
    for width in [642u32, 643] {
        let chroma = width.div_ceil(2);
        let frame = || painted(I420Buffer::with_strides(width, 361, 672, 336, 336));
        assert!(chroma <= 336);
        check_on(frame, mask(), None);
        check_on(
            frame,
            mask().into_matte(),
            Some(&picture_of(width as usize, 361)),
        );
    }
}

#[test]
fn streaming_readback_copy_handles_all_alignments_and_lengths() {
    let mut empty = [];
    copy_from_readback(&[], &mut empty);
    let source_backing: Vec<u8> = (0..512)
        .map(|index| ((index * 37 + 11) % 251) as u8)
        .collect();
    for source_offset in 0..16 {
        for destination_offset in [0usize, 1, 7, 15] {
            for length in [0, 1, 7, 15, 16, 17, 31, 32, 63, 64, 65, 127, 128, 129, 255] {
                let source = &source_backing[source_offset..source_offset + length];
                let mut destination_backing = vec![0xFFu8; destination_offset + length + 16];
                let destination =
                    &mut destination_backing[destination_offset..destination_offset + length];
                copy_from_readback(source, destination);
                assert_eq!(
                    destination, source,
                    "mismatch for source_offset={source_offset} destination_offset={destination_offset} length={length}"
                );
                assert!(
                    destination_backing[..destination_offset]
                        .iter()
                        .all(|&byte| byte == 0xFF),
                    "overwrote before destination slice"
                );
                assert!(
                    destination_backing[destination_offset + length..]
                        .iter()
                        .all(|&byte| byte == 0xFF),
                    "overwrote past destination slice"
                );
            }
        }
    }
}

#[test]
#[should_panic]
fn streaming_readback_copy_rejects_mismatched_lengths() {
    let mut destination = [0u8; 15];
    copy_from_readback(&[1u8; 16], &mut destination);
}

#[test]
fn transient_timeout_does_not_poison_device_and_recovers_on_next_frame() {
    let Some(mut effects) = gpu() else {
        return;
    };
    let size = 4 * 1024 * 1024usize;
    let src = effects.upload(
        "timeout src",
        &vec![0x5Au8; size],
        UPLOAD.union(wgpu::BufferUsages::COPY_SRC),
    );
    let readback = effects.effects.pool.get(
        &effects.effects.gpu.device,
        "cells readback",
        size,
        READBACK,
    );
    let mut encoder = effects
        .gpu
        .device
        .create_command_encoder(&Default::default());
    encoder.copy_buffer_to_buffer(&src, 0, &readback, 0, size as u64);
    let shared = effects.gpu.clone();
    let mut in_flight = shared.in_flight.lock().unwrap();
    let timeout_res = shared.finish_with_wait(
        encoder,
        &readback,
        size,
        Duration::ZERO,
        &mut in_flight,
        |_| {},
    );
    if matches!(timeout_res, Err(GpuError::Timeout)) {
        assert!(
            effects.gpu.check().is_ok(),
            "transient timeout must not poison the shared GPU device"
        );
        assert!(
            in_flight.is_some(),
            "timed-out submission must be retained for non-blocking polling"
        );
        drop(in_flight);
        effects.pool.discard("cells readback");
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(effects.poll_in_flight(), Ok(GpuPollStatus::Pending)) {
            assert!(
                Instant::now() < deadline,
                "in-flight submission never finished"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            shared.in_flight.lock().unwrap().is_none(),
            "completed submission must be cleared after poll_in_flight returns Ready"
        );
    } else {
        drop(in_flight);
    }

    let mut cpu = frame();
    let matte = refine(&mask(), Planes::of(&cpu));
    composite(&mut cpu, &matte, Backdrop::Blur);

    let mut gpu_buf = frame();
    effects
        .compose(&mut gpu_buf, &mask(), None)
        .expect("GPU compose recovers after transient timeout");
    assert_close(&cpu, &gpu_buf);
}

#[test]
fn compose_lock_contention_returns_busy_without_blocking() {
    let lock = Arc::new(Mutex::new(()));
    let guard = try_lock_compose(&lock).expect("unlocked compose lock succeeds");

    let contender_lock = lock.clone();
    let result = std::thread::spawn(move || try_lock_compose(&contender_lock).map(|_| ()))
        .join()
        .expect("contender thread finished");
    assert!(matches!(result, Err(GpuError::Busy)));
    assert_eq!(GpuComposeError::from(GpuError::Busy), GpuComposeError::Busy);

    drop(guard);
    assert!(try_lock_compose(&lock).is_ok());
}

#[test]
fn overlapping_compose_on_shared_device_returns_busy_without_touching_frame() {
    let Some(first) = gpu() else {
        return;
    };
    let mut second = GpuEffects::new().expect("second camera start");
    assert!(Arc::ptr_eq(&first.gpu, &second.gpu));

    let guard = first
        .gpu
        .in_flight
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut untouched = frame();
    let before = untouched.data().0.to_vec();
    let busy = second.compose(&mut untouched, &mask(), None);
    assert!(matches!(busy, Err(GpuError::Busy)));
    assert_eq!(untouched.data().0, before.as_slice());

    drop(guard);
    second
        .compose(&mut untouched, &mask(), None)
        .expect("compose succeeds once prior worker releases shared GPU lock");
}

#[test]
fn a_new_camera_does_not_submit_behind_unfinished_work_of_the_last_one() {
    let Some(first) = gpu() else {
        return;
    };
    let shared = first.gpu.clone();
    let mut second = GpuEffects::new().expect("second camera start");
    let encoder = shared.device.create_command_encoder(&Default::default());
    let submission = shared.queue.submit(std::iter::once(encoder.finish()));
    *shared.in_flight.lock().unwrap() = Some(InFlight {
        submission,
        since: Instant::now(),
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buffer = frame();
    loop {
        match second.compose(&mut buffer, &mask(), None) {
            Ok(()) => break,
            Err(error) => assert_eq!(error, GpuError::Busy),
        }
        assert!(Instant::now() < deadline, "the work never finished");
    }
    assert!(shared.in_flight.lock().unwrap().is_none());
}

#[test]
fn shared_slot_reports_fresh_open_then_reuse_and_fresh_after_failure() {
    let mut slot: Option<Result<Arc<AtomicBool>, GpuError>> = None;
    let mut opens = 0usize;

    let (first, first_reused) = open_or_reuse_shared(
        &mut slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            opens += 1;
            Ok(AtomicBool::new(true))
        },
    )
    .expect("first open succeeds");
    assert!(!first_reused);
    assert_eq!(opens, 1);

    let (second, second_reused) = open_or_reuse_shared(
        &mut slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            opens += 1;
            Ok(AtomicBool::new(true))
        },
    )
    .expect("second open reuses healthy slot");
    assert!(second_reused);
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(opens, 1);

    // Simulate device fault on the shared context; next open must rebuild and report reused = false.
    first.store(false, Ordering::Relaxed);
    let (third, third_reused) = open_or_reuse_shared(
        &mut slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            opens += 1;
            Ok(AtomicBool::new(true))
        },
    )
    .expect("third open rebuilds after failure");
    assert!(!third_reused);
    assert!(!Arc::ptr_eq(&first, &third));
    assert_eq!(opens, 2);
}

#[test]
fn shared_slot_retries_no_adapter_but_caches_disabled_permanently() {
    let mut transient_slot: Option<Result<Arc<AtomicBool>, GpuError>> = None;
    let mut transient_opens = 0usize;

    let first = open_or_reuse_shared(
        &mut transient_slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            transient_opens += 1;
            Err(GpuError::NoAdapter("transient adapter failure".into()))
        },
    );
    assert!(matches!(first, Err(GpuError::NoAdapter(_))));
    assert!(
        transient_slot.is_none(),
        "NoAdapter must not be cached permanently in the shared slot"
    );
    assert_eq!(transient_opens, 1);

    let (recovered, reused) = open_or_reuse_shared(
        &mut transient_slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            transient_opens += 1;
            Ok(AtomicBool::new(true))
        },
    )
    .expect("subsequent open after NoAdapter retries and succeeds");
    assert!(!reused);
    assert!(recovered.load(Ordering::Relaxed));
    assert_eq!(transient_opens, 2);

    let mut disabled_slot: Option<Result<Arc<AtomicBool>, GpuError>> = None;
    let mut disabled_opens = 0usize;

    let first_disabled = open_or_reuse_shared(
        &mut disabled_slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            disabled_opens += 1;
            Err(GpuError::Disabled)
        },
    );
    assert!(matches!(first_disabled, Err(GpuError::Disabled)));
    assert!(matches!(disabled_slot, Some(Err(GpuError::Disabled))));
    assert_eq!(disabled_opens, 1);

    let second_disabled = open_or_reuse_shared(
        &mut disabled_slot,
        |healthy| healthy.load(Ordering::Relaxed),
        || {
            disabled_opens += 1;
            Ok(AtomicBool::new(true))
        },
    );
    assert!(matches!(second_disabled, Err(GpuError::Disabled)));
    assert_eq!(
        disabled_opens, 1,
        "Disabled must stay cached without invoking the opener again"
    );
}

#[test]
fn factory_reports_reused_on_subsequent_open() {
    let Some(first) = gpu() else {
        return;
    };
    let second = GpuEffects::new().expect("second camera start");
    assert!(second.reused());
    assert_eq!(second.open_info().adapter_name, first.adapter_name());
    assert!(second.open_info().reused);

    let via_factory = WgpuCompositorFactory
        .open()
        .expect("factory open reuses shared GPU context");
    assert!(via_factory.open_info().reused);
    assert_eq!(via_factory.open_info().adapter_name, first.adapter_name());
}

#[test]
fn frame_plan_reuses_bind_groups_across_steady_frames_and_rebuilds_on_change() {
    let Some(mut gpu) = gpu() else {
        return;
    };
    let person_mask = mask();

    let mut first = frame();
    gpu.compose(&mut first, &person_mask, None)
        .expect("first frame");
    assert_eq!(gpu.plan_rebuilds, 1);

    let mut second = frame();
    gpu.compose(&mut second, &person_mask, None)
        .expect("second frame");
    assert_eq!(
        gpu.plan_rebuilds, 1,
        "steady-state frame with identical layout must reuse cached bind groups"
    );
    assert_eq!(first.data().0, second.data().0);

    // Switching to a picture backdrop must invalidate and rebuild the plan.
    let backdrop = picture();
    let mut with_pic = frame();
    gpu.compose(&mut with_pic, &person_mask, Some(&backdrop))
        .expect("picture frame");
    assert_eq!(gpu.plan_rebuilds, 2);

    let mut with_pic_2 = frame();
    gpu.compose(&mut with_pic_2, &person_mask, Some(&backdrop))
        .expect("second picture frame");
    assert_eq!(
        gpu.plan_rebuilds, 2,
        "steady-state picture frame must reuse cached bind groups"
    );
    assert_eq!(with_pic.data().0, with_pic_2.data().0);
}

#[test]
fn a_frame_the_gpu_did_not_write_is_not_taken_for_a_new_one() {
    let Some(mut gpu) = gpu() else {
        return;
    };
    gpu.compose(&mut frame(), &mask(), None).expect("first");
    gpu.drop_submission = true;
    let mut second = frame();
    let result = gpu.compose(&mut second, &mask(), None);
    assert!(matches!(result, Err(GpuError::Device(_))), "{result:?}");
    assert_eq!(
        second.data(),
        frame().data(),
        "the processor gets the raw frame"
    );
    assert!(gpu.check().is_err(), "the next camera opens a new device");
}
