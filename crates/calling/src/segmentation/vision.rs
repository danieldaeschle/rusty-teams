//! The person mask Apple's Vision framework computes on macOS, preferred over
//! the ONNX ladder while it keeps up. Everything after the mask (smoothing,
//! edge filter, compositing) is the same as for the models.
// The policy and the mask helpers serve the macOS segmenter and, on every
// platform, the tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::collections::VecDeque;
use std::time::Duration;

use libwebrtc::native::yuv_helper::i420_to_argb;
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::mask::Mask;

#[cfg(target_os = "macos")]
use std::time::Instant;

#[cfg(target_os = "macos")]
use super::LadderSegmenter;
#[cfg(target_os = "macos")]
use crate::blur::MaskInference;
#[cfg(target_os = "macos")]
use crate::error::{Error, Result};

/// A mask may take this long and still leave a frame at 30 fps.
const BUDGET: Duration = Duration::from_millis(15);
const WINDOW: usize = 20;
const FAILURES_BEFORE_OFF: u32 = 3;
/// Vision's mask is finer than the frame needs; a wider picture only costs time.
const MAX_WIDTH: u32 = 512;

/// The Vision quality levels we use, best mask first. `accurate` is left out:
/// it is meant for photos, not for a live frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    Balanced,
    Fast,
}

impl Quality {
    fn next(self) -> Option<Quality> {
        match self {
            Quality::Balanced => Some(Quality::Fast),
            Quality::Fast => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Quality::Balanced => "vision-balanced",
            Quality::Fast => "vision-fast",
        }
    }
}

/// What the policy decided after one mask or one failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    None,
    Quality(Quality),
    Off,
}

/// Steps Vision down from balanced to fast and then out of the way: a mask
/// that costs more than `BUDGET` on most frames of a window is not worth the
/// wait, and a request that keeps failing is not worth the try.
#[derive(Debug)]
struct Policy {
    quality: Option<Quality>,
    timings: VecDeque<Duration>,
    failures: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Policy::new()
    }
}

impl Policy {
    fn new() -> Policy {
        Policy {
            quality: Some(Quality::Balanced),
            timings: VecDeque::new(),
            failures: 0,
        }
    }

    /// The quality to ask for, `None` once Vision is out.
    fn quality(&self) -> Option<Quality> {
        self.quality
    }

    /// One mask arrived, `took` after the request started.
    fn record(&mut self, took: Duration) -> Change {
        let Some(quality) = self.quality else {
            return Change::None;
        };
        self.failures = 0;
        self.timings.push_back(took);
        if self.timings.len() > WINDOW {
            self.timings.pop_front();
        }
        if self.timings.len() < WINDOW {
            return Change::None;
        }
        let mut sorted: Vec<Duration> = self.timings.iter().copied().collect();
        sorted.sort_unstable();
        // The lower median, so a window needs 11 of 20 slow frames, a majority.
        if sorted[(sorted.len() - 1) / 2] <= BUDGET {
            return Change::None;
        }
        self.timings.clear();
        self.quality = quality.next();
        match self.quality {
            Some(next) => Change::Quality(next),
            None => Change::Off,
        }
    }

    /// Vision gave no usable mask this frame. The timings stay: a source that
    /// fails now and then is still too slow if the masks it does return are.
    fn failed(&mut self) -> Change {
        if self.quality.is_none() {
            return Change::None;
        }
        self.failures += 1;
        if self.failures < FAILURES_BEFORE_OFF {
            return Change::None;
        }
        self.quality = None;
        Change::Off
    }
}

/// Whether the mask covers anyone. An empty mask is not a person, and the
/// model gets to answer for it: the room must never show through.
pub fn has_person(mask: &Mask) -> bool {
    mask.values.iter().any(|&value| value >= 0.5)
}

/// The size Vision gets the frame in: scaled down to `MAX_WIDTH`, because the mask is finer than
/// the frame needs.
fn request_size(width: u32, height: u32) -> (u32, u32) {
    if width <= MAX_WIDTH {
        return (width, height);
    }
    let height = (u64::from(height) * u64::from(MAX_WIDTH) / u64::from(width)) as u32;
    (MAX_WIDTH, height.max(2) & !1)
}

/// Writes the frame in its `request_size` as B,G,R,A into rows of `row_bytes`.
fn write_bgra(frame: &I420Buffer, row_bytes: usize, bytes: &mut [u8]) {
    let size = request_size(frame.width(), frame.height());
    let scaled = (size != (frame.width(), frame.height()))
        .then(|| frame.scale(size.0 as i32, size.1 as i32));
    let source = scaled.as_ref().unwrap_or(frame);
    let (stride_y, stride_u, stride_v) = source.strides();
    let (plane_y, plane_u, plane_v) = source.data();
    // ARGB is B,G,R,A in memory on little-endian.
    i420_to_argb(
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        bytes,
        row_bytes as u32,
        size.0 as i32,
        size.1 as i32,
    );
}

fn rows_fit(width: usize, height: usize, row_bytes: usize, length: usize) -> bool {
    if width == 0 || height == 0 || row_bytes < width {
        return false;
    }
    row_bytes
        .checked_mul(height - 1)
        .and_then(|rows| rows.checked_add(width))
        .is_some_and(|needed| length >= needed)
}

/// A mask from 8-bit rows of `row_bytes`, one value per cell, as Vision writes
/// them: a row can be padded, so the rows are taken one at a time.
fn mask_from_bytes(width: usize, height: usize, row_bytes: usize, bytes: &[u8]) -> Option<Mask> {
    if !rows_fit(width, height, row_bytes, bytes.len()) {
        return None;
    }
    let mut values = Vec::with_capacity(width * height);
    for row in 0..height {
        let line = &bytes[row * row_bytes..][..width];
        values.extend(line.iter().map(|&value| f32::from(value) / 255.));
    }
    Some(Mask::new(width, height, values))
}

/// Vision in front of the model ladder. A frame Vision cannot answer for
/// still gets a mask from the ladder, so the background is never shown.
#[cfg(target_os = "macos")]
pub struct VisionSegmenter {
    fallback: LadderSegmenter,
    policy: Policy,
    /// The quality that answered the last frame, `None` when the ladder did.
    answered: Option<Quality>,
}

#[cfg(target_os = "macos")]
impl VisionSegmenter {
    pub fn new(fallback: LadderSegmenter) -> VisionSegmenter {
        VisionSegmenter {
            fallback,
            policy: Policy::new(),
            answered: None,
        }
    }

    /// One Vision mask, `None` when Vision is out or its mask holds nobody.
    fn vision(&mut self, frame: &I420Buffer) -> Option<Mask> {
        let quality = self.policy.quality()?;
        let started = Instant::now();
        let mask = apple::mask(frame, quality);
        let took = started.elapsed();
        match mask {
            Ok(mask) => {
                let change = self.policy.record(took);
                self.log(change);
                // Nobody in the frame, or Vision lost them: the model answers.
                if !has_person(&mask) {
                    return None;
                }
                self.answered = Some(quality);
                Some(mask)
            }
            Err(error) => {
                log::warn!("segmentation: apple vision failed: {error}");
                let change = self.policy.failed();
                self.log(change);
                None
            }
        }
    }

    fn log(&self, change: Change) {
        match change {
            Change::None => {}
            Change::Quality(quality) => {
                log::info!("segmentation: apple vision is slow, now {}", quality.name());
            }
            Change::Off => {
                log::warn!("segmentation: apple vision is slow or fails, the model takes over");
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl MaskInference for VisionSegmenter {
    fn infer(&mut self, frame: I420Buffer) -> Result<Mask> {
        if let Some(mask) = self.vision(&frame) {
            return Ok(mask);
        }
        self.answered = None;
        self.fallback.infer(frame)
    }

    fn accelerated(&self) -> bool {
        self.answered.is_some() || self.fallback.accelerated()
    }

    fn model(&self) -> &'static str {
        match self.answered {
            Some(quality) => quality.name(),
            None => self.fallback.model(),
        }
    }
}

/// One Vision quality alone, without the step-down and without the model behind it, so a
/// measurement shows what Vision does. A mask that holds nobody is returned as it is.
#[cfg(target_os = "macos")]
pub struct FixedVision(pub Quality);

#[cfg(target_os = "macos")]
impl MaskInference for FixedVision {
    fn infer(&mut self, frame: I420Buffer) -> Result<Mask> {
        apple::mask(&frame, self.0)
            .map_err(|error| Error::Webrtc(format!("segmentation: apple vision: {error}")))
    }
}

#[cfg(target_os = "macos")]
mod apple {
    use std::ffi::c_void;

    use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};
    use objc2::msg_send;
    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::NSString;

    use super::{Quality, mask_from_bytes, request_size, write_bgra};
    use crate::mask::Mask;

    /// `kCVPixelFormatType_OneComponent8` from CoreVideo.
    const MASK_FORMAT_ONE_COMPONENT_8: u32 = 0x4C30_3038;
    /// `kCVPixelFormatType_32BGRA`.
    const FRAME_FORMAT_BGRA: u32 = 0x4247_5241;
    /// `kCVPixelBufferLock_ReadOnly`.
    const LOCK_READ_ONLY: u64 = 1;

    // `objc_getClass` only finds a class once its framework is loaded, and
    // nothing here calls a C function of Vision itself.
    #[link(name = "Vision", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVPixelBufferCreate(
            allocator: *const c_void,
            width: usize,
            height: usize,
            format: u32,
            attributes: *const c_void,
            pixel_buffer: *mut *mut c_void,
        ) -> i32;
        fn CVPixelBufferRelease(pixel_buffer: *mut c_void);
        fn CVPixelBufferLockBaseAddress(pixel_buffer: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(pixel_buffer: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(pixel_buffer: *mut c_void) -> *mut c_void;
        fn CVPixelBufferGetDataSize(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetWidth(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetHeight(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetBytesPerRow(pixel_buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetPixelFormatType(pixel_buffer: *mut c_void) -> u32;
    }

    fn class(name: &std::ffi::CStr) -> Result<&'static AnyClass, String> {
        AnyClass::get(name).ok_or_else(|| format!("{name:?} is missing"))
    }

    /// The quality level as the header numbers it: accurate 0, balanced 1, fast 2.
    fn level(quality: Quality) -> usize {
        match quality {
            Quality::Balanced => 1,
            Quality::Fast => 2,
        }
    }

    /// The frame as Vision reads it without decoding anything.
    struct FrameBuffer(*mut c_void);

    impl FrameBuffer {
        fn new(frame: &I420Buffer) -> Result<FrameBuffer, String> {
            let (width, height) = request_size(frame.width(), frame.height());
            let mut pixels = std::ptr::null_mut();
            let status = unsafe {
                CVPixelBufferCreate(
                    std::ptr::null(),
                    width as usize,
                    height as usize,
                    FRAME_FORMAT_BGRA,
                    std::ptr::null(),
                    &mut pixels,
                )
            };
            if status != 0 || pixels.is_null() {
                return Err(format!("no buffer for the frame, error {status}"));
            }
            let buffer = FrameBuffer(pixels);
            if unsafe { CVPixelBufferLockBaseAddress(pixels, 0) } != 0 {
                return Err("the frame buffer cannot be written".to_owned());
            }
            let base = unsafe { CVPixelBufferGetBaseAddress(pixels) }.cast::<u8>();
            let row_bytes = unsafe { CVPixelBufferGetBytesPerRow(pixels) };
            let written = !base.is_null();
            if written {
                // Every row has `row_bytes`, and nobody else has the buffer yet.
                let bytes =
                    unsafe { std::slice::from_raw_parts_mut(base, row_bytes * height as usize) };
                write_bgra(frame, row_bytes, bytes);
            }
            unsafe { CVPixelBufferUnlockBaseAddress(pixels, 0) };
            written
                .then_some(buffer)
                .ok_or_else(|| "the frame buffer has no pixels".to_owned())
        }
    }

    impl Drop for FrameBuffer {
        fn drop(&mut self) {
            unsafe { CVPixelBufferRelease(self.0) };
        }
    }

    /// One person mask from Vision. Runs inside one autorelease pool: every object below is freed
    /// when it ends, also on the error paths.
    pub(super) fn mask(frame: &I420Buffer, quality: Quality) -> Result<Mask, String> {
        // A new request for every frame: a kept one is not faster, and its fast masks change with
        // the frames before.
        autoreleasepool(|_| {
            let request = new_request(quality)?;
            let mask = perform(&request, frame)?;
            Ok(match quality {
                // Balanced already hugs the outline; tightening it pulls the edge into the person.
                Quality::Balanced => mask.into_tight(),
                Quality::Fast => mask,
            })
        })
    }

    fn new_request(quality: Quality) -> Result<Retained<AnyObject>, String> {
        let request: Allocated<AnyObject> =
            unsafe { msg_send![class(c"VNGeneratePersonSegmentationRequest")?, alloc] };
        let request: Option<Retained<AnyObject>> = unsafe { msg_send![request, init] };
        let request = request.ok_or("the vision request did not initialize")?;
        unsafe {
            let _: () = msg_send![&request, setQualityLevel: level(quality)];
            let _: () = msg_send![&request, setOutputPixelFormat: MASK_FORMAT_ONE_COMPONENT_8];
        }
        Ok(request)
    }

    fn perform(request: &AnyObject, frame: &I420Buffer) -> Result<Mask, String> {
        let buffer = FrameBuffer::new(frame)?;
        let requests: Retained<AnyObject> =
            unsafe { msg_send![class(c"NSArray")?, arrayWithObject: request] };
        let options: Retained<AnyObject> =
            unsafe { msg_send![class(c"NSDictionary")?, dictionary] };
        let handler: Allocated<AnyObject> =
            unsafe { msg_send![class(c"VNImageRequestHandler")?, alloc] };
        let handler: Option<Retained<AnyObject>> =
            unsafe { msg_send![handler, initWithCVPixelBuffer: buffer.0, options: &*options] };
        let handler = handler.ok_or("the vision handler did not initialize")?;
        let mut error: *mut AnyObject = std::ptr::null_mut();
        // BOOL is a C bool only on arm64; Bool reads both.
        let succeeded: Bool =
            unsafe { msg_send![&handler, performRequests: &*requests, error: &mut error] };
        if !succeeded.as_bool() {
            return Err(error_message(error));
        }
        let results: Option<Retained<AnyObject>> = unsafe { msg_send![request, results] };
        let observation: Option<Retained<AnyObject>> =
            results.and_then(|results| unsafe { msg_send![&results, firstObject] });
        let observation = observation.ok_or("vision found no person mask")?;
        // CVPixelBufferRef is a CF pointer, not an object.
        let pixel_buffer: *mut c_void = unsafe { msg_send![&observation, pixelBuffer] };
        read_mask(pixel_buffer)
    }

    fn error_message(error: *mut AnyObject) -> String {
        if error.is_null() {
            return "vision failed without a reason".to_owned();
        }
        let code: isize = unsafe { msg_send![error, code] };
        let description: Option<Retained<NSString>> =
            unsafe { msg_send![error, localizedDescription] };
        match description {
            Some(description) => format!("vision failed with error {code}: {description}"),
            None => format!("vision failed with error {code}"),
        }
    }

    fn read_mask(pixel_buffer: *mut c_void) -> Result<Mask, String> {
        if pixel_buffer.is_null() {
            return Err("vision returned no mask".to_owned());
        }
        if unsafe { CVPixelBufferLockBaseAddress(pixel_buffer, LOCK_READ_ONLY) } != 0 {
            return Err("the vision mask cannot be read".to_owned());
        }
        let mask = read_locked(pixel_buffer);
        unsafe { CVPixelBufferUnlockBaseAddress(pixel_buffer, LOCK_READ_ONLY) };
        mask
    }

    fn read_locked(pixel_buffer: *mut c_void) -> Result<Mask, String> {
        let (width, height, row_bytes, data_size, format) = unsafe {
            (
                CVPixelBufferGetWidth(pixel_buffer),
                CVPixelBufferGetHeight(pixel_buffer),
                CVPixelBufferGetBytesPerRow(pixel_buffer),
                CVPixelBufferGetDataSize(pixel_buffer),
                CVPixelBufferGetPixelFormatType(pixel_buffer),
            )
        };
        let base = unsafe { CVPixelBufferGetBaseAddress(pixel_buffer) }.cast::<u8>();
        if base.is_null() || data_size == 0 {
            return Err("the vision mask has no pixels".to_owned());
        }
        // The buffer belongs to the observation and lives until the pool ends.
        let bytes = unsafe { std::slice::from_raw_parts(base, data_size) };
        if format != MASK_FORMAT_ONE_COMPONENT_8 {
            return Err(format!("vision mask format {format:#x}"));
        }
        mask_from_bytes(width, height, row_bytes, bytes)
            .ok_or_else(|| "the vision mask is shorter than its size".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(policy: &mut Policy, took: Duration, times: usize) -> Vec<Change> {
        (0..times).map(|_| policy.record(took)).collect()
    }

    #[test]
    fn a_model_that_keeps_up_stays_on_balanced() {
        let mut policy = Policy::new();
        let changes = record(&mut policy, BUDGET / 2, WINDOW * 3);
        assert!(changes.iter().all(|change| *change == Change::None));
        assert_eq!(policy.quality(), Some(Quality::Balanced));
    }

    #[test]
    fn a_slow_model_drops_to_fast_and_then_out() {
        let mut policy = Policy::new();
        let slow = BUDGET + Duration::from_millis(5);
        assert!(
            record(&mut policy, slow, WINDOW - 1)
                .iter()
                .all(|c| *c == Change::None)
        );
        assert_eq!(policy.record(slow), Change::Quality(Quality::Fast));
        assert_eq!(policy.quality(), Some(Quality::Fast));
        assert!(
            record(&mut policy, slow, WINDOW - 1)
                .iter()
                .all(|c| *c == Change::None)
        );
        assert_eq!(policy.record(slow), Change::Off);
        assert_eq!(policy.quality(), None);
    }

    #[test]
    fn a_single_slow_frame_among_fast_ones_does_not_count() {
        // The window is a median, so one slow frame does not drop the quality.
        let mut policy = Policy::new();
        record(&mut policy, BUDGET / 2, WINDOW - 1);
        assert_eq!(policy.record(BUDGET * 4), Change::None);
        assert_eq!(policy.quality(), Some(Quality::Balanced));
    }

    #[test]
    fn half_the_window_slow_is_not_a_majority() {
        let mut policy = Policy::new();
        let slow = BUDGET + Duration::from_millis(1);
        record(&mut policy, slow, WINDOW / 2);
        record(&mut policy, BUDGET / 2, WINDOW / 2);
        assert_eq!(policy.quality(), Some(Quality::Balanced));
        record(&mut policy, slow, WINDOW / 2 + 1);
        assert_eq!(policy.quality(), Some(Quality::Fast));
    }

    #[test]
    fn a_failure_keeps_the_slow_timings() {
        let mut policy = Policy::new();
        let slow = BUDGET + Duration::from_millis(1);
        record(&mut policy, slow, WINDOW - 1);
        policy.failed();
        policy.record(slow);
        assert_eq!(policy.quality(), Some(Quality::Fast));
    }

    #[test]
    fn a_policy_that_is_off_stays_off() {
        let mut policy = Policy::new();
        for _ in 0..FAILURES_BEFORE_OFF {
            policy.failed();
        }
        assert_eq!(policy.record(BUDGET / 2), Change::None);
        assert_eq!(policy.quality(), None);
    }

    #[test]
    fn a_failure_streak_turns_vision_off() {
        let mut policy = Policy::new();
        assert_eq!(policy.failed(), Change::None);
        assert_eq!(policy.failed(), Change::None);
        assert_eq!(policy.failed(), Change::Off);
        assert_eq!(policy.quality(), None);
        assert_eq!(policy.failed(), Change::None);
    }

    #[test]
    fn a_mask_between_failures_starts_the_streak_again() {
        let mut policy = Policy::new();
        policy.failed();
        policy.failed();
        policy.record(BUDGET / 2);
        assert_eq!(policy.failed(), Change::None);
        assert_eq!(policy.quality(), Some(Quality::Balanced));
    }

    /// Another colour in every quarter, as R,G,B.
    fn colour_at(x: u32, y: u32, (width, height): (u32, u32)) -> [u8; 3] {
        match (x < width / 2, y < height / 2) {
            (true, true) => [200, 40, 90],
            (false, true) => [30, 120, 60],
            (true, false) => [90, 90, 200],
            (false, false) => [240, 220, 30],
        }
    }

    #[test]
    fn a_frame_is_written_at_its_own_size_or_at_the_cap() {
        for (size, expected) in [
            ((160, 90), (160, 90)),
            ((161, 91), (161, 91)),
            ((1024, 576), (512, 288)),
            ((1023, 577), (512, 288)),
        ] {
            let (width, height) = size;
            assert_eq!(request_size(width, height), expected);
            let rgba: Vec<u8> = (0..width * height)
                .flat_map(|index| {
                    let [red, green, blue] = colour_at(index % width, index / width, size);
                    [red, green, blue, 255]
                })
                .collect();
            let frame = crate::camera::i420_from_rgba(&rgba, width, height);
            let row_bytes = expected.0 as usize * 4 + 64;
            let mut bytes = vec![7u8; row_bytes * expected.1 as usize];
            write_bgra(&frame, row_bytes, &mut bytes);
            for (y, row) in (0u32..).zip(bytes.chunks_exact(row_bytes)) {
                let (pixels, padding) = row.split_at(expected.0 as usize * 4);
                assert!(padding.iter().all(|&byte| byte == 7), "the padding stays");
                for (x, pixel) in (0u32..).zip(pixels.chunks_exact(4)) {
                    // Scaling and chroma mix the colours where the quarters meet.
                    if x.abs_diff(expected.0 / 2) < 4 || y.abs_diff(expected.1 / 2) < 4 {
                        continue;
                    }
                    let [red, green, blue] = colour_at(x, y, expected);
                    for (written, wanted) in pixel.iter().zip([blue, green, red, 255]) {
                        assert!(written.abs_diff(wanted) <= 4, "{size:?} {x},{y}: {pixel:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn an_empty_mask_is_no_person() {
        assert!(!has_person(&Mask::default()));
        assert!(!has_person(&Mask::filled(4, 3, 0.49)));
        assert!(has_person(&Mask::filled(4, 3, 0.5)));
        let mut mask = Mask::filled(4, 3, 0.);
        mask.values[7] = 0.9;
        assert!(has_person(&mask));
    }

    #[test]
    fn bytes_are_read_row_by_row_past_the_padding() {
        let bytes = [255, 0, 9, 128, 255, 9];
        let mask = mask_from_bytes(2, 2, 3, &bytes).unwrap();
        assert_eq!((mask.width, mask.height), (2, 2));
        assert_eq!(mask.values, vec![1., 0., 128. / 255., 1.]);
    }

    #[test]
    fn a_short_or_narrow_row_is_refused() {
        assert!(mask_from_bytes(2, 2, 3, &[0; 4]).is_none());
        assert!(mask_from_bytes(4, 1, 3, &[0; 6]).is_none());
        assert!(mask_from_bytes(0, 1, 0, &[]).is_none());
        assert!(mask_from_bytes(1, 0, 4, &[0; 4]).is_none());
        assert!(mask_from_bytes(usize::MAX, 2, usize::MAX, &[]).is_none());
        let exact = mask_from_bytes(2, 1, 2, &[10, 20]).unwrap();
        assert_eq!(exact.values, vec![10. / 255., 20. / 255.]);
    }
}
