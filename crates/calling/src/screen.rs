use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use libwebrtc::desktop_capturer::{
    CaptureError, CaptureSource, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions,
    PortalPickerEvent,
};
use libwebrtc::native::yuv_helper::{argb_scale, argb_to_i420};
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::capture::Capture;
use crate::content_camera::{ContentCamera, capture_content};
use crate::error::{Error, Result};
use crate::notices::STOP_REASON_NO_PICTURE;
use crate::video_frame::VideoPicture;
use crate::win_timer::HighResSleep;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Screen,
    Window,
    /// A whiteboard or a document in front of the camera.
    Camera,
}

impl ShareKind {
    fn source_type(self) -> Option<DesktopCaptureSourceType> {
        match self {
            ShareKind::Screen => Some(DesktopCaptureSourceType::Screen),
            ShareKind::Window => Some(DesktopCaptureSourceType::Window),
            ShareKind::Camera => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSource {
    pub id: u64,
    pub kind: ShareKind,
    pub title: String,
    /// Which camera shows it, for `ShareKind::Camera`.
    pub camera: Option<ContentCamera>,
}

impl ShareSource {
    pub fn of_camera(content: ContentCamera, title: String) -> Self {
        ShareSource {
            id: 0,
            kind: ShareKind::Camera,
            title,
            camera: Some(content),
        }
    }

    pub fn label(&self) -> String {
        match (self.kind, self.title.trim()) {
            (ShareKind::Screen, "") => "Entire screen".to_owned(),
            (_, "") => "Window".to_owned(),
            (_, title) => title.to_owned(),
        }
    }
}

fn capturer(kind: ShareKind) -> Option<DesktopCapturer> {
    capturer_for(kind, CaptureWay::Usual)
}

fn capturer_for(kind: ShareKind, way: CaptureWay) -> Option<DesktopCapturer> {
    let mut options = DesktopCapturerOptions::new(kind.source_type()?);
    options.set_include_cursor(true);
    options.set_allow_wgc(way == CaptureWay::Usual);
    DesktopCapturer::new(options)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureWay {
    Usual,
    /// Desktop duplication on Windows. The mouse pointer may be missing in it.
    Older,
}

/// On some PCs Windows Graphics Capture starts and never delivers a picture. WebRTC leaves it only
/// after a permanent error, which does not come then. A window has no other way that shows
/// everything in it.
fn capture_ways(kind: ShareKind, windows: bool) -> &'static [CaptureWay] {
    match kind {
        ShareKind::Screen if windows => &[CaptureWay::Usual, CaptureWay::Older],
        _ => &[CaptureWay::Usual],
    }
}

#[cfg(windows)]
fn selectable_window(id: u64) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW};
    let window = HWND(id as usize as *mut _);
    shareable_window_style(unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32)
}

#[cfg(windows)]
fn shareable_window_style(style: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE;
    // Some shells set APPWINDOW on non-activating surfaces to expose a taskbar entry.
    style & WS_EX_NOACTIVATE.0 == 0
}

#[cfg(windows)]
#[test]
fn shell_overlays_are_excluded_but_activatable_palettes_remain() {
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    assert!(!shareable_window_style(
        (WS_EX_NOACTIVATE | WS_EX_APPWINDOW).0
    ));
    assert!(!shareable_window_style(
        (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0
    ));
    assert!(shareable_window_style(WS_EX_TOOLWINDOW.0));
    assert!(shareable_window_style(WS_EX_APPWINDOW.0));
}

fn sources_of(kind: ShareKind) -> Vec<(ShareSource, CaptureSource)> {
    let Some(capturer) = capturer(kind) else {
        return Vec::new();
    };
    capturer
        .get_source_list()
        .into_iter()
        .filter(|_source| {
            #[cfg(windows)]
            if kind == ShareKind::Window {
                return selectable_window(_source.id());
            }
            true
        })
        .map(|source| {
            (
                ShareSource {
                    id: source.id(),
                    kind,
                    title: source.title(),
                    camera: None,
                },
                source,
            )
        })
        .collect()
}

pub fn list_share_sources() -> Vec<ShareSource> {
    [ShareKind::Screen, ShareKind::Window]
        .into_iter()
        .flat_map(|kind| sources_of(kind).into_iter().map(|(source, _)| source))
        .collect()
}

const THUMBNAIL_ATTEMPTS: u32 = 5;
const SOURCE_GONE_AFTER: Duration = Duration::from_secs(3);
/// Without a first picture everybody, the user too, only sees "Loading".
const FIRST_PICTURE_LIMIT: Duration = Duration::from_secs(10);

/// How a capture gets to its first picture. A capture that never works can look like one that is
/// about to: the system reports a dropped frame as a temporary error.
struct CaptureStart {
    started: Instant,
    settled: bool,
    temporary: u32,
    failed: u32,
    empty: u32,
}

impl CaptureStart {
    fn new(started: Instant) -> Self {
        CaptureStart {
            started,
            settled: false,
            temporary: 0,
            failed: 0,
            empty: 0,
        }
    }

    fn note_error(&mut self, error: CaptureError) {
        match error {
            CaptureError::Temporary => self.temporary += 1,
            _ => self.failed += 1,
        }
    }

    /// The line for the call report, once, with the first picture.
    fn first_picture(&mut self, now: Instant) -> Option<String> {
        (!self.settled).then(|| self.settle("first picture", now))
    }

    /// The line for the call report when no picture came in time.
    fn gave_up(&mut self, now: Instant, limit: Duration) -> Option<String> {
        (now.duration_since(self.started) >= limit)
            .then(|| self.ended(now))
            .flatten()
    }

    /// The line for the call report when the capture ends without having shown anything.
    fn ended(&mut self, now: Instant) -> Option<String> {
        (!self.settled).then(|| self.settle("no picture", now))
    }

    fn settle(&mut self, outcome: &str, now: Instant) -> String {
        self.settled = true;
        format!(
            "{outcome} after {} ms, captures before it: {} temporary, {} failed, {} empty",
            now.duration_since(self.started).as_millis(),
            self.temporary,
            self.failed,
            self.empty
        )
    }
}

/// What the capture callback and the loop around it know about one capture.
struct CaptureWatch<R> {
    start: Mutex<CaptureStart>,
    gone_since: Mutex<Option<Instant>>,
    report: R,
}

impl<R: Fn(String)> CaptureWatch<R> {
    fn new(report: R) -> Self {
        CaptureWatch {
            start: Mutex::new(CaptureStart::new(Instant::now())),
            gone_since: Mutex::default(),
            report,
        }
    }

    fn settle(&self, line: impl FnOnce(&mut CaptureStart) -> Option<String>) -> bool {
        let line = self
            .start
            .lock()
            .ok()
            .and_then(|mut start| line(&mut start));
        let settled = line.is_some();
        if let Some(line) = line {
            (self.report)(line);
        }
        settled
    }

    fn note_error(&self, error: CaptureError) {
        if let Ok(mut start) = self.start.lock() {
            start.note_error(error);
        }
        if matches!(error, CaptureError::Permanent | CaptureError::SourceGone)
            && let Ok(mut since) = self.gone_since.lock()
        {
            since.get_or_insert_with(Instant::now);
        }
    }

    fn note_frame(&self, has_picture: bool) {
        if let Ok(mut since) = self.gone_since.lock() {
            *since = None;
        }
        self.settle(|start| {
            if has_picture {
                return start.first_picture(Instant::now());
            }
            start.empty += 1;
            None
        });
    }

    fn failed_for(&self, limit: Duration) -> bool {
        self.gone_since
            .lock()
            .is_ok_and(|since| since.is_some_and(|since| since.elapsed() >= limit))
    }

    /// Captures until `stop`, or until the capture turns out not to work. Returns why it ended.
    fn run(
        &self,
        stop: &AtomicBool,
        fps: &AtomicU32,
        limits: CaptureLimits,
        source_listed: impl Fn() -> bool,
        mut capture: impl FnMut(),
    ) -> Option<&'static str> {
        let sleeper = HighResSleep::new();
        while !stop.load(Ordering::SeqCst) {
            let started = Instant::now();
            if self.failed_for(limits.source_gone) {
                let never_shown = self.settle(|start| start.ended(Instant::now()));
                // Windows also calls a capture that cannot start a permanent error.
                return Some(if never_shown && source_listed() {
                    STOP_REASON_NO_PICTURE
                } else {
                    SOURCE_GONE
                });
            }
            if self.settle(|start| start.gave_up(Instant::now(), limits.first_picture)) {
                return Some(STOP_REASON_NO_PICTURE);
            }
            capture();
            let period = Duration::from_secs(1) / fps.load(Ordering::Relaxed).max(1);
            sleeper.sleep_until(started + period);
        }
        // Somebody who stops a share that only says "Loading" is the case the report is for.
        self.settle(|start| start.ended(Instant::now()));
        None
    }
}

#[derive(Clone, Copy)]
struct CaptureLimits {
    first_picture: Duration,
    source_gone: Duration,
}

const CAPTURE_LIMITS: CaptureLimits = CaptureLimits {
    first_picture: FIRST_PICTURE_LIMIT,
    source_gone: SOURCE_GONE_AFTER,
};
/// Another way to capture is left, so a share does not have to wait long for this one.
const LIMITS_BEFORE_ANOTHER_WAY: CaptureLimits = CaptureLimits {
    first_picture: Duration::from_secs(4),
    source_gone: SOURCE_GONE_AFTER,
};
const SOURCE_GONE: &str = "the shared source is gone";
const THUMBNAIL_RETRY: Duration = Duration::from_millis(40);

/// Takes a picture of every source `next` hands out. The sources are listed once, not for each
/// picture.
pub fn share_thumbnails(
    next: impl Fn() -> Option<ShareSource>,
    max_width: u32,
    max_height: u32,
    taken: impl Fn(ShareSource, VideoPicture),
) {
    let mut listed: Vec<(ShareSource, CaptureSource)> = Vec::new();
    let mut kinds = Vec::new();
    while let Some(wanted) = next() {
        if !kinds.contains(&wanted.kind) {
            kinds.push(wanted.kind);
            listed.extend(sources_of(wanted.kind));
        }
        let Some(index) = listed
            .iter()
            .position(|(source, _)| source.id == wanted.id && source.kind == wanted.kind)
        else {
            continue;
        };
        let (_, raw) = listed.swap_remove(index);
        if let Some(picture) = share_thumbnail(wanted.kind, raw, max_width, max_height) {
            taken(wanted, picture);
        }
    }
}

fn share_thumbnail(
    kind: ShareKind,
    source: CaptureSource,
    max_width: u32,
    max_height: u32,
) -> Option<VideoPicture> {
    let mut capturer = capturer(kind)?;
    let captured: Arc<Mutex<Option<VideoPicture>>> = Arc::default();
    let sink = captured.clone();
    capturer.start_capture(Some(source), move |result| {
        let Ok(frame) = result else { return };
        let (width, height) = (frame.width().max(0) as u32, frame.height().max(0) as u32);
        if let Some(picture) = scaled_bgra(
            frame.data(),
            width,
            height,
            frame.stride(),
            max_width,
            max_height,
        ) && let Ok(mut slot) = sink.lock()
        {
            *slot = Some(picture);
        }
    });
    for _ in 0..THUMBNAIL_ATTEMPTS {
        pump_messages();
        capturer.capture_frame();
        if let Some(picture) = captured.lock().ok().and_then(|mut slot| slot.take()) {
            return Some(picture);
        }
        std::thread::sleep(THUMBNAIL_RETRY);
    }
    None
}

// Windows Graphics Capture hands frames to a DispatcherQueue on this thread; without a pump none arrive.
#[cfg(windows)]
fn pump_messages() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            let _ = DispatchMessageW(&message);
        }
    }
}

#[cfg(not(windows))]
fn pump_messages() {}

fn scaled_bgra(
    bytes: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    max_width: u32,
    max_height: u32,
) -> Option<VideoPicture> {
    if width == 0
        || height == 0
        || (stride as usize) < width as usize * 4
        || bytes.len() < stride as usize * height as usize
    {
        return None;
    }
    let scale = (max_width as f32 / width as f32)
        .min(max_height as f32 / height as f32)
        .min(1.);
    let (target_width, target_height) = (
        ((width as f32 * scale) as u32).max(1),
        ((height as f32 * scale) as u32).max(1),
    );
    let mut bgra = Vec::with_capacity(target_width as usize * target_height as usize * 4);
    for row in 0..target_height {
        let source_row = (row as u64 * height as u64 / target_height as u64) as usize;
        for column in 0..target_width {
            let source_column = (column as u64 * width as u64 / target_width as u64) as usize;
            let offset = source_row * stride as usize + source_column * 4;
            bgra.extend_from_slice(&[bytes[offset], bytes[offset + 1], bytes[offset + 2], u8::MAX]);
        }
    }
    Some(VideoPicture {
        width: target_width,
        height: target_height,
        bgra,
    })
}

pub(crate) const SHARE_SEND_MAX_FS: u32 = 8160;
const MACROBLOCK: u32 = 16;

pub enum ScreenFrame {
    I420(I420Buffer),
    #[cfg(target_os = "linux")]
    Native(libwebrtc::video_frame::native::NativeBuffer),
}

fn macroblocks(width: u32, height: u32) -> u32 {
    width.div_ceil(MACROBLOCK) * height.div_ceil(MACROBLOCK)
}

fn even(value: u32) -> u32 {
    value & !1
}

fn buffer_covers(bytes: &[u8], width: u32, height: u32, stride: u32) -> bool {
    width >= 2
        && height >= 2
        && stride as usize >= width as usize * 4
        && bytes.len() >= stride as usize * height as usize
}

pub fn fit_share_size(width: u32, height: u32, max_fs: u32) -> (u32, u32) {
    let (width, height) = (even(width), even(height));
    if width < 2 || height < 2 || max_fs == 0 || macroblocks(width, height) <= max_fs {
        return (width, height);
    }
    let mut scale = (f64::from(macroblocks(width, height)) / f64::from(max_fs)).sqrt();
    let mut target_width = even((f64::from(width) / scale) as u32).max(2);
    let mut target_height = even((f64::from(height) / scale) as u32).max(2);
    while macroblocks(target_width, target_height) > max_fs && target_width > 2 && target_height > 2
    {
        scale *= 1.05;
        target_width = even((f64::from(width) / scale) as u32).max(2);
        target_height = even((f64::from(height) / scale) as u32).max(2);
    }
    (target_width, target_height)
}

fn scale_bgra_into(
    bytes: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    target_width: u32,
    target_height: u32,
    scratch: &mut Vec<u8>,
) {
    let needed = target_width as usize * target_height as usize * 4;
    if scratch.len() != needed {
        scratch.resize(needed, 0);
        if scratch.capacity() > needed.saturating_mul(2) {
            scratch.shrink_to(needed);
        }
    }
    argb_scale(
        bytes,
        stride,
        width as i32,
        height as i32,
        scratch,
        target_width * 4,
        target_width as i32,
        target_height as i32,
    );
}

fn share_frame(
    bytes: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    scratch: &mut Vec<u8>,
) -> Option<I420Buffer> {
    let (width, height) = (even(width), even(height));
    if !buffer_covers(bytes, width, height, stride) {
        return None;
    }
    let (target_width, target_height) = fit_share_size(width, height, SHARE_SEND_MAX_FS);
    if target_width == width && target_height == height {
        if !scratch.is_empty() {
            *scratch = Vec::new();
        }
        return Some(i420_from_bgra(bytes, width, height, stride));
    }
    scale_bgra_into(
        bytes,
        width,
        height,
        stride,
        target_width,
        target_height,
        scratch,
    );
    Some(i420_from_bgra(
        scratch,
        target_width,
        target_height,
        target_width * 4,
    ))
}

/// Turns captured frames into pictures to send. A shared screen mostly stands still, and the same
/// frame then comes again and again: its first repeat is converted and kept, later ones copy that.
#[derive(Default)]
struct SharePictures {
    scratch: Vec<u8>,
    still: Option<I420Buffer>,
}

impl SharePictures {
    fn picture(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        changed: bool,
    ) -> Option<I420Buffer> {
        if changed {
            self.still = None;
            return share_frame(bytes, width, height, stride, &mut self.scratch);
        }
        if self.still.is_none() {
            self.still = share_frame(bytes, width, height, stride, &mut self.scratch);
        }
        // A copy: the presenter is drawn into the picture that goes out.
        let still = self.still.as_ref()?;
        Some(still.scale(still.width() as i32, still.height() as i32))
    }
}

fn i420_from_bgra(bytes: &[u8], width: u32, height: u32, stride: u32) -> I420Buffer {
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    argb_to_i420(
        bytes,
        stride,
        plane_y,
        stride_y,
        plane_u,
        stride_u,
        plane_v,
        stride_v,
        width as i32,
        height as i32,
    );
    buffer
}

/// `ended` runs at most once, when the share stops on its own: with the reason
/// to show, or with `None` when the user stopped it outside the app.
pub fn start_screen_capture(
    wanted: ShareSource,
    fps: Arc<AtomicU32>,
    mut deliver: impl FnMut(I420Buffer) + Send + 'static,
    ended: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Capture> {
    start_screen_capture_frames(
        wanted,
        fps,
        move |frame| match frame {
            ScreenFrame::I420(buffer) => deliver(buffer),
            #[cfg(target_os = "linux")]
            ScreenFrame::Native(native) => {
                if let Some(buffer) = native.try_to_i420() {
                    deliver(buffer);
                }
            }
        },
        |_| {},
        ended,
    )
}

pub(crate) fn start_screen_capture_frames(
    wanted: ShareSource,
    fps: Arc<AtomicU32>,
    deliver: impl FnMut(ScreenFrame) + Send + 'static,
    report: impl Fn(String) + Send + Sync + 'static,
    ended: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Capture> {
    if let Some(content) = &wanted.camera {
        let mut deliver = deliver;
        return capture_content(
            content,
            move |picture| deliver(ScreenFrame::I420(picture)),
            ended,
        );
    }
    if current_share_picker() == SharePicker::Portal {
        let ended = Arc::new(Mutex::new(Some(ended)));
        let failed = ended.clone();
        return start_portal_capture_frames(
            wanted.kind,
            fps,
            deliver,
            move |follow| {
                if let PortalFollowUp::Notice(text) = follow
                    && let Some(failed) = take_once(&failed)
                {
                    failed(Some(text.to_owned()));
                }
            },
            move |reason| {
                if let Some(ended) = take_once(&ended) {
                    ended(reason);
                }
            },
        );
    }
    Capture::spawn_thread("screen-capture", move |stop| {
        let (deliver, report) = (Arc::new(Mutex::new(deliver)), Arc::new(report));
        let ways = capture_ways(wanted.kind, cfg!(windows));
        let reason = first_that_shows(ways, |way, limits| {
            let ways_report = report.clone();
            let report = move |line: String| match way {
                CaptureWay::Usual => ways_report(line),
                CaptureWay::Older => ways_report(format!("without Graphics Capture: {line}")),
            };
            capture_source(&wanted, way, limits, &stop, &fps, deliver.clone(), report)
        });
        if let Some(reason) = reason {
            ended(Some(reason.to_owned()));
        }
    })
    .map_err(|error| Error::Webrtc(format!("screen thread: {error}")))
}

/// Goes on to the next way only when one showed nothing at all.
fn first_that_shows(
    ways: &[CaptureWay],
    mut capture: impl FnMut(CaptureWay, CaptureLimits) -> Option<&'static str>,
) -> Option<&'static str> {
    let (last, earlier) = ways.split_last()?;
    for way in earlier {
        let reason = capture(*way, LIMITS_BEFORE_ANOTHER_WAY);
        if reason != Some(STOP_REASON_NO_PICTURE) {
            return reason;
        }
    }
    capture(*last, CAPTURE_LIMITS)
}

/// Captures until `stop`. Returns why it ended before.
fn capture_source<D: FnMut(ScreenFrame) + Send + 'static>(
    wanted: &ShareSource,
    way: CaptureWay,
    limits: CaptureLimits,
    stop: &AtomicBool,
    fps: &AtomicU32,
    deliver: Arc<Mutex<D>>,
    report: impl Fn(String) + Send + Sync + 'static,
) -> Option<&'static str> {
    let Some(source) = sources_of(wanted.kind)
        .into_iter()
        .find(|(source, _)| source.id == wanted.id)
        .map(|(_, raw)| raw)
    else {
        report("not started, the source is not listed".to_owned());
        return Some(SOURCE_GONE);
    };
    let Some(mut capturer) = capturer_for(wanted.kind, way) else {
        report("not started, no capturer".to_owned());
        return Some("screen capture is not available");
    };
    let watch = Arc::new(CaptureWatch::new(report));
    let frames = watch.clone();
    let mut scaled_scratch = Vec::new();
    capturer.start_capture(Some(source), move |result| {
        let frame = match result {
            Ok(frame) => frame,
            Err(error) => return frames.note_error(error),
        };
        let (width, height) = (frame.width() as u32 & !1, frame.height() as u32 & !1);
        let picture = share_frame(
            frame.data(),
            width,
            height,
            frame.stride(),
            &mut scaled_scratch,
        );
        frames.note_frame(picture.is_some());
        if let Some(picture) = picture
            && let Ok(mut deliver) = deliver.lock()
        {
            deliver(ScreenFrame::I420(picture));
        }
    });
    let listed = || {
        sources_of(wanted.kind)
            .iter()
            .any(|(source, _)| source.id == wanted.id)
    };
    watch.run(stop, fps, limits, listed, || {
        pump_messages();
        capturer.capture_frame();
    })
}

fn take_once<F>(slot: &Mutex<Option<F>>) -> Option<F> {
    slot.lock().ok()?.take()
}

/// Where the share menu gets its sources. Wayland and macOS use a system dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharePicker {
    List,
    Portal,
}

pub fn share_picker_for(wayland_display: Option<&str>) -> SharePicker {
    share_picker_for_host(cfg!(target_os = "macos"), wayland_display)
}

pub fn share_picker_for_host(macos: bool, wayland_display: Option<&str>) -> SharePicker {
    if macos {
        return SharePicker::Portal;
    }
    match wayland_display {
        Some(value) if !value.is_empty() => SharePicker::Portal,
        _ => SharePicker::List,
    }
}

pub fn current_share_picker() -> SharePicker {
    share_picker_for(std::env::var("WAYLAND_DISPLAY").ok().as_deref())
}

/// Portal menus must not enumerate or thumbnail sources. That would open the dialog early.
pub fn share_sources_for_menu(picker: SharePicker, sources: Vec<ShareSource>) -> Vec<ShareSource> {
    match picker {
        SharePicker::Portal => Vec::new(),
        SharePicker::List => sources,
    }
}

pub use crate::notices::{PORTAL_UNAVAILABLE_NOTICE, SHARE_SOURCE_GONE_NOTICE};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalFollowUp {
    Share(ShareSource),
    Quiet,
    Notice(&'static str),
}

pub fn portal_follow_up(event: PortalPickerEvent, source: Option<ShareSource>) -> PortalFollowUp {
    match event {
        PortalPickerEvent::Selected => match source {
            Some(source) => PortalFollowUp::Share(source),
            None => PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE),
        },
        PortalPickerEvent::Cancelled => PortalFollowUp::Quiet,
        PortalPickerEvent::Failed => PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerOutcome {
    Portal(PortalPickerEvent),
    SourceGone,
}

fn picker_follow_up(outcome: PickerOutcome, source: Option<ShareSource>) -> PortalFollowUp {
    match outcome {
        PickerOutcome::Portal(event) => portal_follow_up(event, source),
        PickerOutcome::SourceGone => PortalFollowUp::Notice(SHARE_SOURCE_GONE_NOTICE),
    }
}

/// What a frame result says about a system picker without a delegated
/// controller (macOS). Frames start once a source is picked. A cancel turns
/// into `Cancelled`, a disappearing source turns into `SourceGone`, and a
/// capture that fails to start turns into `Failed`.
fn picker_event_from_frame<T>(
    result: &std::result::Result<T, CaptureError>,
) -> Option<PickerOutcome> {
    match result {
        Ok(_) => Some(PickerOutcome::Portal(PortalPickerEvent::Selected)),
        Err(CaptureError::Permanent | CaptureError::StoppedByUser) => {
            Some(PickerOutcome::Portal(PortalPickerEvent::Cancelled))
        }
        Err(CaptureError::SourceGone) => Some(PickerOutcome::SourceGone),
        Err(CaptureError::StartFailed | CaptureError::Interrupted) => {
            Some(PickerOutcome::Portal(PortalPickerEvent::Failed))
        }
        Err(CaptureError::Temporary) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveShareStop {
    Quiet,
    Notice(&'static str),
}

/// Classifies an error received while a portal share is active.
///
/// Wayland reports a desktop stop, a closed window, and a PipeWire or compositor
/// failure after the first frame all as `Permanent`. Those stay quiet: the portal
/// does not say which one it was, and a notice would fire on every Stop sharing.
/// A permanent error before the first frame still shows a notice. macOS uses
/// `StoppedByUser` for the menu-bar stop, so a later `Permanent` there stays a
/// failure notice.
fn active_portal_error(
    error: CaptureError,
    delegated: bool,
    seen_frame: bool,
) -> Option<ActiveShareStop> {
    match error {
        CaptureError::StoppedByUser => Some(ActiveShareStop::Quiet),
        CaptureError::Permanent if delegated && seen_frame => Some(ActiveShareStop::Quiet),
        CaptureError::StartFailed | CaptureError::Interrupted => {
            Some(ActiveShareStop::Notice(crate::notices::STOP_REASON_MACOS))
        }
        CaptureError::Permanent => {
            Some(ActiveShareStop::Notice(crate::notices::STOP_REASON_SYSTEM))
        }
        CaptureError::Temporary | CaptureError::SourceGone => None,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn start_portal_capture(
    kind: ShareKind,
    fps: Arc<AtomicU32>,
    mut deliver: impl FnMut(I420Buffer) + Send + 'static,
    outcome: impl FnOnce(PortalFollowUp) + Send + 'static,
    ended: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Capture> {
    start_portal_capture_frames(
        kind,
        fps,
        move |frame| match frame {
            ScreenFrame::I420(buffer) => deliver(buffer),
            #[cfg(target_os = "linux")]
            ScreenFrame::Native(native) => {
                if let Some(buffer) = native.try_to_i420() {
                    deliver(buffer);
                }
            }
        },
        outcome,
        ended,
    )
}

pub(crate) fn start_portal_capture_frames(
    kind: ShareKind,
    fps: Arc<AtomicU32>,
    mut deliver: impl FnMut(ScreenFrame) + Send + 'static,
    outcome: impl FnOnce(PortalFollowUp) + Send + 'static,
    ended: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Capture> {
    Capture::spawn_thread("portal-share", move |stop| {
        #[cfg(target_os = "linux")]
        if let Some(preflight) = crate::wayland_dmabuf::preflight() {
            crate::wayland_dmabuf::run_dmabuf_portal_capture(
                kind, fps, preflight, &stop, deliver, outcome, ended,
            );
            return;
        }
        libwebrtc::desktop_capturer::ensure_shared_glib_loop();
        let Some(mut capturer) = capturer(kind) else {
            outcome(PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE));
            return;
        };
        let mut last_fps = fps.load(Ordering::Relaxed).max(1);
        capturer.set_max_frame_rate(last_fps);
        // The Wayland portal reports the pick through a delegated picker. The
        // macOS system picker has none: it opens in `start_capture` and the
        // outcome shows in the frame results.
        let delegated = capturer.has_delegated_picker();
        if !delegated && !cfg!(target_os = "macos") {
            outcome(PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE));
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let frame_events = (!delegated).then(|| sender.clone());
        let selected = Arc::new(AtomicBool::new(false));
        let gate = selected.clone();
        // A closed window gets the same grace as in the source list: it may
        // reopen, and the remote side keeps the last frame meanwhile.
        let gone_since: Arc<Mutex<Option<Instant>>> = Arc::default();
        let gone_mark = gone_since.clone();
        let active_end: Arc<Mutex<Option<ActiveShareStop>>> = Arc::default();
        let end_mark = active_end.clone();
        let seen_frame = Arc::new(AtomicBool::new(false));
        let mut pictures = SharePictures::default();
        capturer.start_capture(None, move |result| {
            if !gate.load(Ordering::SeqCst) {
                let Some(events) = &frame_events else { return };
                let Some(event) = picker_event_from_frame(&result) else {
                    return;
                };
                let _ = events.send(event);
                if event != PickerOutcome::Portal(PortalPickerEvent::Selected) {
                    return;
                }
                gate.store(true, Ordering::SeqCst);
            }
            match result {
                Ok(frame) => {
                    seen_frame.store(true, Ordering::SeqCst);
                    if let Ok(mut since) = gone_mark.lock() {
                        *since = None;
                    }
                    let (width, height) = (frame.width() as u32 & !1, frame.height() as u32 & !1);
                    if let Some(picture) = pictures.picture(
                        frame.data(),
                        width,
                        height,
                        frame.stride(),
                        frame.changed(),
                    ) {
                        deliver(ScreenFrame::I420(picture));
                    }
                }
                Err(CaptureError::Temporary) => {
                    if let Ok(mut since) = gone_mark.lock() {
                        *since = None;
                    }
                }
                Err(CaptureError::SourceGone) => {
                    if let Ok(mut since) = gone_mark.lock() {
                        since.get_or_insert_with(Instant::now);
                    }
                }
                Err(error) => {
                    if let Some(stop_reason) =
                        active_portal_error(error, delegated, seen_frame.load(Ordering::SeqCst))
                        && let Ok(mut slot) = end_mark.lock()
                    {
                        slot.get_or_insert(stop_reason);
                    }
                }
            }
        });
        if delegated {
            capturer.watch_picker(move |event| {
                let _ = sender.send(PickerOutcome::Portal(event));
            });
            capturer.ensure_picker_visible();
        }
        let event = loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            if !delegated {
                capturer.capture_frame();
            }
            match receiver.recv_timeout(Duration::from_millis(40)) {
                Ok(event) => break event,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    outcome(PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE));
                    return;
                }
            }
        };
        if stop.load(Ordering::SeqCst) {
            return;
        }
        // The portal already bound this stream. Looking the source up again, or
        // selecting that id, is what used to tear the stream down and report
        // "the shared source is gone".
        let source = if event == PickerOutcome::Portal(PortalPickerEvent::Selected) {
            selected.store(true, Ordering::SeqCst);
            Some(ShareSource {
                id: 0,
                kind,
                title: String::new(),
                camera: None,
            })
        } else {
            None
        };
        let follow = picker_follow_up(event, source);
        if !matches!(follow, PortalFollowUp::Share(_)) {
            outcome(follow);
            return;
        }
        if delegated {
            capturer.capture_frame();
        }
        outcome(follow);
        let reason = loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let target_fps = fps.load(Ordering::Relaxed).max(1);
            if target_fps != last_fps {
                capturer.set_max_frame_rate(target_fps);
                last_fps = target_fps;
            }
            capturer.capture_frame();
            if let Some(end) = active_end.lock().ok().and_then(|mut slot| slot.take()) {
                break match end {
                    ActiveShareStop::Quiet => None,
                    ActiveShareStop::Notice(text) => Some(text),
                };
            }
            let gone = gone_since
                .lock()
                .is_ok_and(|since| since.is_some_and(|since| since.elapsed() >= SOURCE_GONE_AFTER));
            if gone {
                break Some("the shared source is gone");
            }
            std::thread::sleep(Duration::from_secs(1) / target_fps);
        };
        if !stop.load(Ordering::SeqCst) {
            ended(reason.map(str::to_owned));
        }
    })
    .map_err(|error| Error::Webrtc(format!("portal thread: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_share_fits_the_send_budget_and_a_short_buffer_does_not() {
        use libwebrtc::video_frame::VideoBuffer;
        let (width, height) = fit_share_size(2560, 1440, SHARE_SEND_MAX_FS);
        assert!(macroblocks(width, height) <= SHARE_SEND_MAX_FS);
        let bytes = vec![0u8; 2560 * 1440 * 4];
        let mut scratch = Vec::new();
        let frame = share_frame(&bytes, 2560, 1440, 2560 * 4, &mut scratch).expect("scaled");
        assert!(macroblocks(frame.width(), frame.height()) <= SHARE_SEND_MAX_FS);
        let first_ptr = scratch.as_ptr();
        let first_cap = scratch.capacity();
        let second = share_frame(&bytes, 2560, 1440, 2560 * 4, &mut scratch).expect("reused");
        assert_eq!(
            (second.width(), second.height()),
            (frame.width(), frame.height())
        );
        assert_eq!(scratch.as_ptr(), first_ptr);
        assert_eq!(scratch.capacity(), first_cap);
        assert!(share_frame(&[0u8; 8], 4, 2, 16, &mut scratch).is_none());
    }

    #[test]
    fn a_still_share_repeats_its_picture_and_shows_the_next_change() {
        let (width, height) = (2560, 1440);
        let frame = |seed: usize| -> Vec<u8> {
            (0..width as usize * height as usize * 4)
                .map(|index| (index * 31 / 7 + seed) as u8)
                .collect()
        };
        let planes = |picture: &I420Buffer| {
            let (y, u, v) = picture.data();
            [y.to_vec(), u.to_vec(), v.to_vec()]
        };
        let (first, second) = (frame(0), frame(90));
        let mut pictures = SharePictures::default();
        let mut take = |bytes: &[u8], changed| {
            pictures
                .picture(bytes, width, height, width * 4, changed)
                .expect("a picture")
        };
        let shown = planes(&take(&first, true));
        // The presenter drawn into one picture is not in the next.
        take(&first, false).data_mut().0.fill(0);
        assert!(planes(&take(&first, false)) == shown);
        // The kept picture is used, the pixels are not read again.
        assert!(planes(&take(&second, false)) == shown);
        let next = planes(&take(&second, true));
        assert!(next != shown);
        assert!(planes(&take(&second, false)) == next);
    }

    #[test]
    fn a_capture_that_never_shows_anything_gives_up_once() {
        let started = Instant::now();
        let mut start = CaptureStart::new(started);
        start.note_error(CaptureError::Temporary);
        start.note_error(CaptureError::Temporary);
        start.note_error(CaptureError::Permanent);
        start.empty += 1;
        let limit = started + FIRST_PICTURE_LIMIT;
        assert_eq!(
            start.gave_up(limit - Duration::from_millis(1), FIRST_PICTURE_LIMIT),
            None
        );
        assert_eq!(
            start.gave_up(limit, FIRST_PICTURE_LIMIT).as_deref(),
            Some("no picture after 10000 ms, captures before it: 2 temporary, 1 failed, 1 empty")
        );
        assert_eq!(start.gave_up(limit, FIRST_PICTURE_LIMIT), None);
    }

    #[test]
    fn a_capture_that_showed_a_picture_never_gives_up() {
        let started = Instant::now();
        let mut start = CaptureStart::new(started);
        start.note_error(CaptureError::Temporary);
        let first = started + Duration::from_millis(80);
        assert_eq!(
            start.first_picture(first).as_deref(),
            Some("first picture after 80 ms, captures before it: 1 temporary, 0 failed, 0 empty")
        );
        assert_eq!(start.first_picture(first), None, "reported once");
        start.note_error(CaptureError::Temporary);
        assert_eq!(
            start.gave_up(started + FIRST_PICTURE_LIMIT * 60, FIRST_PICTURE_LIMIT),
            None
        );
    }

    #[test]
    fn a_source_that_goes_before_its_first_picture_is_reported() {
        let started = Instant::now();
        let mut start = CaptureStart::new(started);
        start.note_error(CaptureError::Permanent);
        let line = start.ended(started + SOURCE_GONE_AFTER);
        assert_eq!(
            line.as_deref(),
            Some("no picture after 3000 ms, captures before it: 0 temporary, 1 failed, 0 empty")
        );
    }

    /// Lets time pass for the loop without waiting for it.
    fn age<R: Fn(String)>(watch: &CaptureWatch<R>, by: Duration) {
        watch.start.lock().unwrap().started -= by;
        if let Some(since) = watch.gone_since.lock().unwrap().as_mut() {
            *since -= by;
        }
    }

    /// Runs the capture loop over a fake capturer and returns why it ended and what it reported.
    fn run_capture(
        source_listed: bool,
        mut capture: impl FnMut(&CaptureWatch<Box<dyn Fn(String)>>, &AtomicBool),
    ) -> (Option<&'static str>, Vec<String>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let report: Box<dyn Fn(String)> = Box::new(move |line| sink.lock().unwrap().push(line));
        let watch = CaptureWatch::new(report);
        let stop = AtomicBool::new(false);
        let reason = watch.run(
            &stop,
            &AtomicU32::new(500),
            CAPTURE_LIMITS,
            || source_listed,
            || capture(&watch, &stop),
        );
        let lines = lines.lock().unwrap().clone();
        (reason, lines)
    }

    #[test]
    fn a_screen_without_a_picture_is_captured_the_older_way() {
        use super::CaptureWay::{Older, Usual};
        let tried = |ways: &[super::CaptureWay], outcomes: &[Option<&'static str>]| {
            let mut tried = Vec::new();
            let reason = super::first_that_shows(ways, |way, _| {
                tried.push(way);
                outcomes[tried.len() - 1]
            });
            (tried, reason)
        };
        let screen = super::capture_ways(ShareKind::Screen, true);
        let nothing = Some(STOP_REASON_NO_PICTURE);
        assert_eq!(
            tried(screen, &[nothing, None]),
            (vec![Usual, Older], None),
            "the user stopped the second one"
        );
        assert_eq!(tried(screen, &[nothing, nothing]).1, nothing);
        assert_eq!(
            tried(screen, &[Some(SOURCE_GONE)]),
            (vec![Usual], Some(SOURCE_GONE))
        );
        assert_eq!(tried(screen, &[None]), (vec![Usual], None));
        for ways in [
            super::capture_ways(ShareKind::Window, true),
            super::capture_ways(ShareKind::Screen, false),
        ] {
            assert_eq!(ways, [Usual]);
        }
    }

    #[test]
    fn a_capture_that_only_drops_frames_ends_with_a_reason() {
        let (reason, lines) = run_capture(true, |watch, _| {
            watch.note_error(CaptureError::Temporary);
            age(watch, FIRST_PICTURE_LIMIT);
        });
        assert_eq!(reason, Some(STOP_REASON_NO_PICTURE));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("no picture after"), "{lines:?}");
    }

    #[test]
    fn a_capture_that_cannot_start_is_not_a_source_that_is_gone() {
        let fail = |watch: &CaptureWatch<_>, _: &AtomicBool| {
            watch.note_error(CaptureError::Permanent);
            age(watch, SOURCE_GONE_AFTER);
        };
        let (reason, lines) = run_capture(true, fail);
        assert_eq!(reason, Some(STOP_REASON_NO_PICTURE));
        assert_eq!(lines.len(), 1);
        assert_eq!(run_capture(false, fail).0, Some(SOURCE_GONE));
    }

    #[test]
    fn a_source_that_goes_after_a_picture_is_gone_even_if_it_is_still_listed() {
        let mut shown = false;
        let (reason, lines) = run_capture(true, |watch, _| {
            if std::mem::replace(&mut shown, true) {
                watch.note_error(CaptureError::Permanent);
                age(watch, SOURCE_GONE_AFTER);
            } else {
                watch.note_frame(true);
            }
        });
        assert_eq!(reason, Some(SOURCE_GONE));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("first picture after"), "{lines:?}");
    }

    #[test]
    fn a_share_stopped_before_its_first_picture_is_reported() {
        let (reason, lines) = run_capture(true, |watch, stop| {
            watch.note_error(CaptureError::Temporary);
            stop.store(true, Ordering::SeqCst);
        });
        assert_eq!(reason, None);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("1 temporary"), "{lines:?}");
    }

    #[test]
    fn dropped_frames_after_a_picture_do_not_end_a_share() {
        let mut captures = 0;
        let (reason, lines) = run_capture(true, |watch, stop| {
            captures += 1;
            match captures {
                1 => watch.note_frame(true),
                2..5 => watch.note_error(CaptureError::Temporary),
                _ => stop.store(true, Ordering::SeqCst),
            }
            age(watch, FIRST_PICTURE_LIMIT);
        });
        assert_eq!(reason, None);
        assert_eq!(lines.len(), 1);
    }

    /// `env -u WAYLAND_DISPLAY xvfb-run -s -noreset cargo t a_real_capture_reports -- --ignored`
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an X display"]
    fn a_real_capture_reports_its_first_picture() {
        let source = list_share_sources()
            .into_iter()
            .find(|source| source.kind == ShareKind::Screen)
            .expect("a screen");
        let (lines, reported) = std::sync::mpsc::channel();
        let (pictures, delivered) = std::sync::mpsc::channel();
        let _capture = start_screen_capture_frames(
            source,
            Arc::new(AtomicU32::new(15)),
            move |_| {
                let _ = pictures.send(());
            },
            move |line| {
                let _ = lines.send(line);
            },
            |reason| panic!("the capture ended: {reason:?}"),
        )
        .unwrap();
        let wait = Duration::from_secs(5);
        let line = reported.recv_timeout(wait).expect("no line in the report");
        assert!(line.starts_with("first picture after"), "{line}");
        for _ in 0..3 {
            delivered.recv_timeout(wait).expect("no picture");
        }
        assert!(reported.try_recv().is_err(), "reported once");
    }

    #[test]
    fn sources_get_readable_labels() {
        let screen = ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: String::new(),
            camera: None,
        };
        assert_eq!(screen.label(), "Entire screen");
        let window = ShareSource {
            id: 2,
            kind: ShareKind::Window,
            title: " Notes ".into(),
            camera: None,
        };
        assert_eq!(window.label(), "Notes");
    }

    #[test]
    fn frames_report_the_macos_picker_outcome() {
        assert_eq!(
            picker_event_from_frame(&Ok(())),
            Some(PickerOutcome::Portal(PortalPickerEvent::Selected))
        );
        assert_eq!(
            picker_event_from_frame::<()>(&Err(CaptureError::Permanent)),
            Some(PickerOutcome::Portal(PortalPickerEvent::Cancelled))
        );
        assert_eq!(
            picker_event_from_frame::<()>(&Err(CaptureError::StoppedByUser)),
            Some(PickerOutcome::Portal(PortalPickerEvent::Cancelled))
        );
        assert_eq!(
            picker_event_from_frame::<()>(&Err(CaptureError::StartFailed)),
            Some(PickerOutcome::Portal(PortalPickerEvent::Failed))
        );
        assert_eq!(
            picker_event_from_frame::<()>(&Err(CaptureError::SourceGone)),
            Some(PickerOutcome::SourceGone)
        );
        assert_eq!(
            picker_follow_up(PickerOutcome::SourceGone, None),
            PortalFollowUp::Notice(SHARE_SOURCE_GONE_NOTICE)
        );
        assert_eq!(
            picker_event_from_frame::<()>(&Err(CaptureError::Interrupted)),
            Some(PickerOutcome::Portal(PortalPickerEvent::Failed))
        );
        assert_eq!(
            picker_event_from_frame::<()>(&Err(CaptureError::Temporary)),
            None
        );
    }

    #[test]
    fn active_portal_errors_separate_user_stop_from_failures() {
        assert_eq!(
            active_portal_error(CaptureError::StoppedByUser, false, false),
            Some(ActiveShareStop::Quiet)
        );
        assert_eq!(
            active_portal_error(CaptureError::Interrupted, true, true),
            Some(ActiveShareStop::Notice(crate::notices::STOP_REASON_MACOS))
        );
        assert_eq!(
            active_portal_error(CaptureError::StartFailed, true, true),
            Some(ActiveShareStop::Notice(crate::notices::STOP_REASON_MACOS))
        );
        assert_eq!(
            active_portal_error(CaptureError::Permanent, true, true),
            Some(ActiveShareStop::Quiet)
        );
        assert_eq!(
            active_portal_error(CaptureError::Permanent, true, false),
            Some(ActiveShareStop::Notice(crate::notices::STOP_REASON_SYSTEM))
        );
        assert_eq!(
            active_portal_error(CaptureError::Permanent, false, true),
            Some(ActiveShareStop::Notice(crate::notices::STOP_REASON_SYSTEM))
        );
        assert_eq!(
            active_portal_error(CaptureError::SourceGone, true, true),
            None
        );
        assert_eq!(
            active_portal_error(CaptureError::Temporary, true, true),
            None
        );
    }
}

#[cfg(test)]
mod thumbnail_tests {
    use super::scaled_bgra;

    #[test]
    fn a_thumbnail_keeps_the_aspect_and_drops_the_row_padding() {
        let (width, height, stride) = (8u32, 4u32, 40u32);
        let mut bytes = vec![0u8; (stride * height) as usize];
        for row in 0..height as usize {
            for column in 0..width as usize {
                let offset = row * stride as usize + column * 4;
                bytes[offset..offset + 4].copy_from_slice(&[column as u8, row as u8, 7, 0]);
            }
        }
        let picture = scaled_bgra(&bytes, width, height, stride, 4, 4).unwrap();
        assert_eq!((picture.width, picture.height), (4, 2));
        assert_eq!(picture.bgra.len(), 4 * 2 * 4);
        assert_eq!(&picture.bgra[4..8], &[2, 0, 7, 255]);
        assert!(scaled_bgra(&bytes, width, height, 8, 4, 4).is_none());
    }
}

#[cfg(test)]
mod portal_mode_tests {
    use super::{
        ShareKind, SharePicker, ShareSource, share_picker_for_host, share_sources_for_menu,
    };

    #[test]
    fn portal_mode_follows_wayland_display_and_skips_the_menu_list() {
        assert_eq!(share_picker_for_host(false, None), SharePicker::List);
        assert_eq!(share_picker_for_host(false, Some("")), SharePicker::List);
        assert_eq!(
            share_picker_for_host(false, Some("wayland-1")),
            SharePicker::Portal
        );
        assert_eq!(share_picker_for_host(true, None), SharePicker::Portal);
        assert_eq!(share_picker_for_host(true, Some("")), SharePicker::Portal);
        let sources = vec![ShareSource {
            id: 1,
            kind: ShareKind::Screen,
            title: "Desk".into(),
            camera: None,
        }];
        assert!(share_sources_for_menu(SharePicker::Portal, sources.clone()).is_empty());
        assert_eq!(
            share_sources_for_menu(SharePicker::List, sources.clone()),
            sources
        );
    }
}

#[cfg(test)]
mod portal_share_tests {
    use libwebrtc::desktop_capturer::PortalPickerEvent;

    use super::{
        PORTAL_UNAVAILABLE_NOTICE, PortalFollowUp, ShareKind, ShareSource, portal_follow_up,
    };

    #[test]
    fn portal_share_cancel_is_quiet_and_failure_is_a_notice() {
        let source = ShareSource {
            id: 7,
            kind: ShareKind::Screen,
            title: "Desk".into(),
            camera: None,
        };
        assert!(matches!(
            portal_follow_up(PortalPickerEvent::Selected, Some(source.clone())),
            PortalFollowUp::Share(chosen) if chosen == source
        ));
        assert!(matches!(
            portal_follow_up(PortalPickerEvent::Selected, None),
            PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE)
        ));
        assert!(matches!(
            portal_follow_up(PortalPickerEvent::Cancelled, Some(source.clone())),
            PortalFollowUp::Quiet
        ));
        assert!(matches!(
            portal_follow_up(PortalPickerEvent::Failed, Some(source)),
            PortalFollowUp::Notice(PORTAL_UNAVAILABLE_NOTICE)
        ));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_window_capturer_tests {
    use super::{ShareKind, capturer};

    #[test]
    fn macos_sck_window_capturer_creates_without_opening_picker() {
        // Creating the window capturer on macOS 14+ binds the ScreenCaptureKit
        // single-window backend without invoking SCContentSharingPicker until start.
        let mut window_capturer = capturer(ShareKind::Window).expect("macOS window capturer");
        window_capturer.set_max_frame_rate(15);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod portal_loop_tests {
    #[test]
    fn portal_loop_stays_up_across_ensures() {
        libwebrtc::desktop_capturer::ensure_shared_glib_loop();
        let id = libwebrtc::desktop_capturer::shared_glib_loop_id();
        assert_ne!(id, 0);
        libwebrtc::desktop_capturer::ensure_shared_glib_loop();
        assert_eq!(id, libwebrtc::desktop_capturer::shared_glib_loop_id());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod portal_smoke {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use super::{PortalFollowUp, ShareKind, start_portal_capture};

    #[test]
    fn portal_smoke_captures_after_the_dialog() {
        if std::env::var("PORTAL_SMOKE").ok().as_deref() != Some("1") {
            return;
        }
        let frames = Arc::new(AtomicU32::new(0));
        let counter = frames.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let capture = start_portal_capture(
            ShareKind::Screen,
            Arc::new(AtomicU32::new(5)),
            move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
            },
            move |follow| {
                eprintln!("PORTAL_FOLLOW={follow:?}");
                let _ = sender.send(follow);
            },
            |_| {},
        )
        .expect("portal thread");
        let follow = receiver
            .recv_timeout(Duration::from_secs(40))
            .expect("no portal result in 40s");
        std::thread::sleep(Duration::from_millis(700));
        let count = frames.load(Ordering::Relaxed);
        eprintln!("PORTAL_FRAMES={count}");
        drop(capture);
        match follow {
            PortalFollowUp::Share(_) => {
                assert!(count > 0, "the dialog confirmed, but no frame arrived")
            }
            PortalFollowUp::Quiet => panic!("the dialog was cancelled"),
            PortalFollowUp::Notice(text) => panic!("portal notice: {text}"),
        }
    }
}
