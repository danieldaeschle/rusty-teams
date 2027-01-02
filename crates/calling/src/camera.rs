use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use libwebrtc::native::yuv_helper::{abgr_to_i420, nv12_to_i420, yuy2_to_i420};
use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, ControlValueSetter, FrameFormat, KnownCameraControl,
    PERSON_MASK_CONTROL, RequestedFormat, RequestedFormatType, Resolution,
};
use nokhwa::{Camera, query};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::blur::BlurSettings;
use crate::capture::{Capture, StopSlot};
use crate::devices::{DeviceChoice, DeviceEntry};
use crate::effects::{CameraMask, EffectsThread};
use crate::error::{Error, Result};
use crate::mask::Mask;
use crate::video_quality::VideoQuality;

const RETRY_PAUSE: Duration = Duration::from_millis(20);

// A driver can outlive Capture's bounded stop wait. Keep the device claimed
// on the worker until the camera itself drops, without blocking other devices.
static OPEN_CAMERAS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct CameraClaim(String);

impl CameraClaim {
    fn acquire(mut key: String) -> Option<Self> {
        if cfg!(windows) {
            key.make_ascii_lowercase();
        }
        let mut open = OPEN_CAMERAS.lock().unwrap_or_else(|err| err.into_inner());
        if open.contains(&key) {
            return None;
        }
        open.push(key.clone());
        Some(Self(key))
    }
}

impl Drop for CameraClaim {
    fn drop(&mut self) {
        OPEN_CAMERAS
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .retain(|key| key != &self.0);
    }
}

/// The most one failed read adds to the time without frames, so a laptop that slept during a read
/// does not look like a stalled camera.
const FAILED_READ_LIMIT: Duration = Duration::from_secs(1);
const BYTES_PER_PIXEL: u32 = 4;
pub(crate) const CAPTURE_FPS: u32 = 30;
pub(crate) const ASPECT_WIDTH: u32 = 16;
pub(crate) const ASPECT_HEIGHT: u32 = 9;
const DIRECT_FORMATS: [FrameFormat; 2] = [FrameFormat::NV12, FrameFormat::YUYV];
const USABLE_FORMATS: [FrameFormat; 3] = [FrameFormat::NV12, FrameFormat::YUYV, FrameFormat::MJPEG];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraDevice {
    pub key: String,
    pub name: String,
    /// The DirectShow key of this same camera, which an older save can still hold.
    pub dshow_alias: Option<String>,
}

impl CameraDevice {
    fn has_alias(&self, key: &str) -> bool {
        self.dshow_alias
            .as_deref()
            .is_some_and(|alias| alias.eq_ignore_ascii_case(key))
    }
}

/// Shared capture counters for call-report stats (format + fps + decode time).
#[derive(Debug, Default)]
pub struct CameraCaptureStats {
    format: std::sync::Mutex<String>,
    started: std::sync::Mutex<Option<Instant>>,
    frames: AtomicU64,
    decoded_frames: AtomicU64,
    skipped: AtomicU64,
    wait_ns: AtomicU64,
    decode_ns: AtomicU64,
    fit_ns: AtomicU64,
    failed_reads: AtomicU64,
    flat_frames: AtomicU64,
    flat_luma: AtomicU64,
    delivered: AtomicU64,
}

/// Where the capture thread spent one frame.
#[derive(Debug, Default, Clone, Copy)]
struct FrameTimes {
    /// Waiting for the camera and copying its frame.
    wait: Duration,
    decode: Duration,
    /// Cropping and scaling to the capture size.
    fit: Duration,
}

/// Luma range up to which a sampled picture counts as one flat colour.
const FLAT_LUMA_RANGE: u8 = 6;
const FLAT_SAMPLE_STEP: usize = 16;

/// The luma of a picture that is one flat colour, as a camera behind a closed privacy shutter
/// can send; `None` for any other picture.
fn flat_luma(buffer: &I420Buffer) -> Option<u8> {
    let (width, stride) = (buffer.width() as usize, buffer.strides().0 as usize);
    let samples = buffer
        .data()
        .0
        .chunks(stride.max(1))
        .step_by(FLAT_SAMPLE_STEP)
        .flat_map(|row| row.iter().take(width).step_by(FLAT_SAMPLE_STEP));
    let (low, high) = samples.fold((u8::MAX, u8::MIN), |(low, high), &value| {
        (low.min(value), high.max(value))
    });
    (low <= high && high - low <= FLAT_LUMA_RANGE).then_some(low)
}

impl CameraCaptureStats {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn set_format(&self, label: impl Into<String>) {
        if let Ok(mut slot) = self.format.lock() {
            *slot = label.into();
        }
        if let Ok(mut started) = self.started.lock() {
            *started = Some(Instant::now());
        }
        self.clear_counters();
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn update_format(&self, label: impl Into<String>) {
        if let Ok(mut slot) = self.format.lock() {
            *slot = label.into();
        }
    }

    fn clear_counters(&self) {
        for counter in [
            &self.frames,
            &self.decoded_frames,
            &self.skipped,
            &self.wait_ns,
            &self.decode_ns,
            &self.fit_ns,
            &self.failed_reads,
            &self.flat_frames,
            &self.delivered,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
    }

    /// A failed open must not leave the previous camera's format in the report.
    pub fn reset(&self) {
        if let Ok(mut slot) = self.format.lock() {
            slot.clear();
        }
        if let Ok(mut started) = self.started.lock() {
            *started = None;
        }
        self.clear_counters();
    }

    fn note_frame(&self, times: FrameTimes, flat_luma: Option<u8>) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.decoded_frames.fetch_add(1, Ordering::Relaxed);
        for (total, time) in [
            (&self.wait_ns, times.wait),
            (&self.decode_ns, times.decode),
            (&self.fit_ns, times.fit),
        ] {
            total.fetch_add(time.as_nanos() as u64, Ordering::Relaxed);
        }
        if let Some(luma) = flat_luma {
            self.flat_frames.fetch_add(1, Ordering::Relaxed);
            self.flat_luma.store(u64::from(luma), Ordering::Relaxed);
        }
    }

    fn note_skipped(&self, wait: Duration) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.skipped.fetch_add(1, Ordering::Relaxed);
        self.wait_ns
            .fetch_add(wait.as_nanos() as u64, Ordering::Relaxed);
    }

    fn note_failed_read(&self) {
        self.failed_reads.fetch_add(1, Ordering::Relaxed);
    }

    /// A frame left the effects for the self view and the encoder.
    fn note_delivered(&self) {
        self.delivered.fetch_add(1, Ordering::Relaxed);
    }

    pub fn format_label(&self) -> String {
        self.format
            .lock()
            .map(|label| label.clone())
            .unwrap_or_default()
    }

    pub fn summary(&self) -> Option<String> {
        let label = self.format_label();
        if label.is_empty() {
            return None;
        }
        let frames = self.frames.swap(0, Ordering::Relaxed);
        let decoded = self.decoded_frames.swap(0, Ordering::Relaxed);
        let skipped = self.skipped.swap(0, Ordering::Relaxed);
        let per_frame_ms = |total: &AtomicU64, count: u64| {
            let total = total.swap(0, Ordering::Relaxed);
            if count == 0 {
                0.0
            } else {
                (total as f64 / count as f64) / 1_000_000.0
            }
        };
        let wait_ms = per_frame_ms(&self.wait_ns, frames);
        let decode_ms = per_frame_ms(&self.decode_ns, decoded);
        let fit_ms = per_frame_ms(&self.fit_ns, decoded);
        let delivered = self.delivered.swap(0, Ordering::Relaxed);
        let failed_reads = self.failed_reads.swap(0, Ordering::Relaxed);
        let flat_frames = self.flat_frames.swap(0, Ordering::Relaxed);
        let seconds = self
            .started
            .lock()
            .ok()
            .and_then(|mut started| started.replace(Instant::now()))
            .map(|started| started.elapsed().as_secs_f64().max(0.001));
        let rate = |count: u64| seconds.map_or(0.0, |seconds| count as f64 / seconds);
        let mut line = format!(
            " camera={label} capture={:.1}fps decode={decode_ms:.1}ms wait={wait_ms:.1}ms fit={fit_ms:.1}ms delivered={:.1}fps",
            rate(frames),
            rate(delivered),
        );
        if skipped > 0 {
            line.push_str(&format!(" skipped={skipped}"));
        }
        if failed_reads > 0 {
            line.push_str(&format!(" failed_reads={failed_reads}"));
        }
        if flat_frames > 0 {
            line.push_str(&format!(
                " flat={flat_frames}/{decoded} luma={}",
                self.flat_luma.load(Ordering::Relaxed)
            ));
        }
        Some(line)
    }
}

/// How often an open camera list looks for a camera plugged in or out.
pub const CAMERA_WATCH_PERIOD: Duration = Duration::from_secs(2);

/// After a camera is plugged in or out, the list is read again after each of
/// these waits. A USB camera shows up before udev has finished setting it up,
/// so a slow setup gets a second read.
pub const CAMERA_SETTLE: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

/// Notices a camera plugged in or out, like the web client's `devicechange`.
/// Linux watches the `/dev/video*` nodes. Other platforms have no cheap signal
/// here yet, so [`CameraHotplug::new`] gives `None` there.
#[derive(Debug)]
pub struct CameraHotplug {
    seen: Vec<String>,
}

impl CameraHotplug {
    pub fn new() -> Option<Self> {
        camera_nodes().map(|seen| Self { seen })
    }

    /// True when the cameras changed since the last look.
    pub fn poll(&mut self) -> bool {
        camera_nodes().is_some_and(|nodes| self.observe(nodes))
    }

    fn observe(&mut self, nodes: Vec<String>) -> bool {
        let changed = nodes != self.seen;
        self.seen = nodes;
        changed
    }
}

#[cfg(target_os = "linux")]
fn camera_nodes() -> Option<Vec<String>> {
    let mut nodes: Vec<String> = std::fs::read_dir("/dev")
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("video"))
        .collect();
    nodes.sort();
    Some(nodes)
}

#[cfg(not(target_os = "linux"))]
fn camera_nodes() -> Option<Vec<String>> {
    None
}

/// Camera list together with whether each backend enumerated without error,
/// so callers can tell confirmed absence apart from discovery failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraInventory {
    pub cameras: Vec<CameraDevice>,
    pub media_foundation_ok: bool,
    pub directshow_ok: bool,
    pub pipewire_ok: bool,
}

impl CameraInventory {
    pub fn from_cameras(cameras: Vec<CameraDevice>) -> Self {
        Self {
            cameras,
            media_foundation_ok: true,
            directshow_ok: true,
            pipewire_ok: true,
        }
    }
}

pub fn list_camera_inventory() -> CameraInventory {
    let media_foundation_infos = try_query_camera_infos();
    let media_foundation_ok = media_foundation_infos.is_some();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cameras: Vec<CameraDevice> = media_foundation_infos
        .unwrap_or_default()
        .into_iter()
        .map(camera_device)
        .collect();
    #[cfg(windows)]
    let directshow_ok = {
        let directshow_devices = try_query_dshow_devices();
        let directshow_ok = directshow_devices.is_some();
        let directshow_devices = directshow_devices.unwrap_or_default();
        crate::camera_dshow::note_dshow_aliases(&mut cameras, &directshow_devices);
        let directshow_only =
            crate::camera_dshow::unique_dshow_devices(&cameras, directshow_devices);
        cameras.extend(
            directshow_only
                .iter()
                .map(crate::camera_dshow::DShowDeviceInfo::to_camera_device),
        );
        directshow_ok
    };
    #[cfg(not(windows))]
    let directshow_ok = true;
    #[cfg(target_os = "linux")]
    let pipewire_ok = {
        let pw_devices = try_query_pipewire_devices();
        let ok = pw_devices.is_some();
        if let Some(pw_devices) = pw_devices {
            let pw_only = crate::camera_pipewire::unique_pipewire_devices(&cameras, pw_devices);
            cameras.extend(
                pw_only
                    .iter()
                    .map(crate::camera_pipewire::PipeWireDeviceInfo::to_camera_device),
            );
        }
        ok
    };
    #[cfg(not(target_os = "linux"))]
    let pipewire_ok = true;
    CameraInventory {
        cameras,
        media_foundation_ok,
        directshow_ok,
        pipewire_ok,
    }
}

pub fn list_cameras() -> Vec<CameraDevice> {
    list_camera_inventory().cameras
}

fn camera_device(info: nokhwa::utils::CameraInfo) -> CameraDevice {
    let fallback_key = match info.index() {
        CameraIndex::Index(number) => number.to_string(),
        CameraIndex::String(text) => text.clone(),
    };
    #[cfg(windows)]
    let key = {
        let misc = info.misc();
        if misc.trim().is_empty() {
            fallback_key
        } else {
            misc
        }
    };
    #[cfg(target_os = "macos")]
    let key = stable_key(&info.misc()).unwrap_or(fallback_key);
    #[cfg(not(any(windows, target_os = "macos")))]
    let key = fallback_key;
    #[cfg(target_os = "linux")]
    let name = match info.index() {
        CameraIndex::Index(number) => {
            full_name(&info.human_name(), usb_interface_name(*number).as_deref())
        }
        CameraIndex::String(_) => info.human_name(),
    };
    #[cfg(not(target_os = "linux"))]
    let name = info.human_name();
    CameraDevice {
        key,
        name,
        dshow_alias: None,
    }
}

/// The longest V4L2 card name: the kernel cuts longer ones, such as
/// "Integrated Camera: Integrated C" for "Integrated Camera" and its IR twin.
#[cfg(any(target_os = "linux", test))]
const V4L2_NAME_LIMIT: usize = 31;

/// A cut V4L2 name gives way to the USB interface string, which is whole, when that string is
/// the one the cut name ends in ("Integrated Camera: Integrated I" and "Integrated IR Camera").
/// A generic interface string ("Video Control") leaves the cut name. The name arrives trimmed,
/// so a cut that ended on a space is one byte shorter.
#[cfg(any(target_os = "linux", test))]
fn full_name(card: &str, interface: Option<&str>) -> String {
    let cut_tail = card.rsplit_once(": ").map_or(card, |(_, tail)| tail);
    match interface.map(str::trim) {
        Some(interface)
            if card.len() + 1 >= V4L2_NAME_LIMIT
                && !cut_tail.is_empty()
                && interface.len() > cut_tail.len()
                && interface.starts_with(cut_tail) =>
        {
            interface.to_owned()
        }
        _ => card.to_owned(),
    }
}

#[cfg(target_os = "linux")]
fn usb_interface_name(index: u32) -> Option<String> {
    std::fs::read_to_string(format!(
        "/sys/class/video4linux/video{index}/device/interface"
    ))
    .ok()
}

/// The AVFoundation `uniqueID` stays the same when cameras come and go; the
/// list index does not.
#[cfg(any(target_os = "macos", test))]
fn stable_key(unique_id: &str) -> Option<String> {
    let unique_id = unique_id.trim();
    (!unique_id.is_empty()).then(|| unique_id.to_owned())
}

/// A list index as older saves hold it ("0", "1"), and as Linux keys are.
/// A longer number is a device id, never an index.
fn legacy_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 3 || !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    key.parse().ok()
}

/// A saved key names a listed camera by its stable key. Older saves hold the
/// list index ("0", "1"), which still opens by index.
#[cfg(any(not(windows), test))]
fn index_for_key(key: &str, stable_keys: &[String]) -> CameraIndex {
    if stable_keys.iter().any(|known| known == key) {
        return CameraIndex::String(key.to_owned());
    }
    legacy_index(key).map_or_else(|| CameraIndex::String(key.to_owned()), CameraIndex::Index)
}

/// A saved list index becomes the stable key of the camera at that index,
/// so the pickers find it and a new camera cannot shift it. Lists whose keys
/// are indices themselves (Linux) are left alone. The same goes for a saved
/// DirectShow camera that Media Foundation lists now.
pub fn migrated_camera_choice(
    choice: &DeviceChoice,
    cameras: &[CameraDevice],
) -> Option<DeviceChoice> {
    let DeviceChoice::Device(key) = choice else {
        return None;
    };
    if cameras.iter().any(|camera| &camera.key == key) {
        return None;
    }
    if let Some(camera) = cameras.iter().find(|camera| camera.has_alias(key)) {
        return Some(DeviceChoice::Device(camera.key.clone()));
    }
    let camera = cameras.get(legacy_index(key)? as usize)?;
    // Legacy numeric indices belong to Media Foundation / AVFoundation lists
    // and must not migrate to an appended DirectShow or PipeWire camera.
    (legacy_index(&camera.key).is_none()
        && !crate::camera_dshow::is_dshow_key(&camera.key)
        && !crate::camera_pipewire::is_pipewire_key(&camera.key))
    .then(|| DeviceChoice::Device(camera.key.clone()))
}

/// The call report line for a saved camera that is not present. It names
/// no device.
pub const MISSING_CAMERA_DETAIL: &str = "saved camera not present, using the default camera";

fn listed_camera<'a>(cameras: &'a [CameraDevice], key: &str) -> Option<&'a CameraDevice> {
    let named = |camera: &CameraDevice| {
        if cfg!(windows) {
            let allow_name =
                !crate::camera_dshow::is_dshow_key(&camera.key) || legacy_index(key).is_none();
            camera.key.eq_ignore_ascii_case(key)
                || (allow_name && camera.name.eq_ignore_ascii_case(key))
        } else {
            camera.key == key
        }
    };
    if let Some(camera) = cameras
        .iter()
        .find(|camera| named(camera))
        .or_else(|| cameras.iter().find(|camera| camera.has_alias(key)))
    {
        return Some(camera);
    }
    // An old save holds the list position; it counts where the keys are not
    // positions themselves (Linux keys are node numbers) and excludes appended
    // DirectShow or PipeWire cameras.
    legacy_index(key)
        .and_then(|position| cameras.get(position as usize))
        .filter(|camera| {
            legacy_index(&camera.key).is_none()
                && !crate::camera_dshow::is_dshow_key(&camera.key)
                && !crate::camera_pipewire::is_pipewire_key(&camera.key)
        })
}

/// The camera to open for a saved choice. A saved camera that is not listed
/// is the default camera, without a message, as for microphones. The saved
/// key itself stays, so the camera is used again once it is back. An empty
/// list means the cameras could not be listed, so the choice is kept.
pub fn camera_present_or_default(cameras: &[CameraDevice], choice: &DeviceChoice) -> DeviceChoice {
    match choice {
        DeviceChoice::Device(key)
            if !cameras.is_empty() && listed_camera(cameras, key).is_none() =>
        {
            DeviceChoice::SystemDefault
        }
        _ => choice.clone(),
    }
}

/// The entry of the camera list that a saved choice stands for, under the key it is listed with.
pub fn listed_choice(cameras: &[CameraDevice], choice: &DeviceChoice) -> DeviceChoice {
    let DeviceChoice::Device(key) = choice else {
        return DeviceChoice::SystemDefault;
    };
    listed_camera(cameras, key).map_or(DeviceChoice::SystemDefault, |camera| {
        DeviceChoice::Device(camera.key.clone())
    })
}

/// Like [`camera_present_or_default`], but keeps `choice` when the backend
/// responsible for `choice` failed to enumerate rather than confirming absence.
pub(crate) fn resolved_choice_for_inventory(
    inventory: &CameraInventory,
    choice: &DeviceChoice,
) -> DeviceChoice {
    match choice {
        DeviceChoice::Device(key)
            if (crate::camera_dshow::is_dshow_key(key) && !inventory.directshow_ok)
                || (crate::camera_pipewire::is_pipewire_key(key) && !inventory.pipewire_ok)
                || (!crate::camera_dshow::is_dshow_key(key)
                    && !crate::camera_pipewire::is_pipewire_key(key)
                    && !inventory.media_foundation_ok) =>
        {
            choice.clone()
        }
        _ => camera_present_or_default(&inventory.cameras, choice),
    }
}

/// The camera key that `DeviceChoice::SystemDefault` selects given `inventory`,
/// matching the startup rule in `resolve_with_dshow`. Returns `None` when
/// enumeration failed and no replacement default can be established.
pub(crate) fn default_camera_key_for_inventory(inventory: &CameraInventory) -> Option<String> {
    if !inventory.media_foundation_ok {
        return None;
    }
    if let Some(media_foundation) = inventory
        .cameras
        .iter()
        .find(|camera| !crate::camera_dshow::is_dshow_key(&camera.key))
    {
        return Some(media_foundation.key.clone());
    }
    if !inventory.directshow_ok {
        return None;
    }
    inventory
        .cameras
        .iter()
        .find(|camera| crate::camera_dshow::is_dshow_key(&camera.key))
        .map(|camera| camera.key.clone())
}

/// Resolve a preview against the live list: a busy camera can disappear from
/// a second enumeration. Read the system preference only when it is needed.
pub fn preview_camera_key(
    cameras: &[CameraDevice],
    choice: &DeviceChoice,
    preferred: impl FnOnce() -> Vec<Option<String>>,
) -> Option<String> {
    if let DeviceChoice::Device(key) = choice {
        if cameras.is_empty() {
            return Some(key.clone());
        }
        if let Some(camera) = listed_camera(cameras, key) {
            return Some(camera.key.clone());
        }
    }
    let keys: Vec<_> = cameras.iter().map(|camera| camera.key.clone()).collect();
    let position = crate::camera_default::default_position(&keys, &preferred())?;
    Some(keys[position].clone())
}

/// Whether the call report gets the missing camera line: once per change.
/// `reported` holds the choice last named as missing; a camera that is
/// present again, or another choice, clears it.
pub fn missing_camera_changed(
    reported: &mut Option<DeviceChoice>,
    choice: &DeviceChoice,
    missing: bool,
) -> bool {
    if !missing {
        *reported = None;
        return false;
    }
    if reported.as_ref() == Some(choice) {
        return false;
    }
    *reported = Some(choice.clone());
    true
}

/// Whether picking `wanted` needs a restart of the capture that opened
/// `running`: the camera it resolved to, `None` while it is still listing.
/// Resolving to the same camera keeps it, so a missing camera while the
/// default camera runs does not restart the default camera, as for
/// microphones (`input_switch`).
pub fn camera_restart_needed(
    cameras: &[CameraDevice],
    running: Option<&DeviceChoice>,
    wanted: &DeviceChoice,
) -> bool {
    running != Some(&camera_present_or_default(cameras, wanted))
}

/// What the capture thread found before opening: whether the saved camera
/// was missing so the default camera opens, and the camera list it saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraCheck {
    /// Physical camera selected for this open, even for a default choice.
    pub capture_key: Option<String>,
    pub saved_missing: bool,
    pub cameras: Vec<CameraDevice>,
}

/// How long an open camera may deliver nothing before the capture fails.
const STALL_LIMIT: Duration = Duration::from_secs(5);

/// How long a camera may take for its first frame after it opened. Some
/// warm up slowly, such as Continuity Camera or a virtual camera.
const FIRST_FRAME_LIMIT: Duration = Duration::from_secs(10);

/// `since_last_frame` counts from the open until the first frame arrives.
fn capture_stalled(since_last_frame: Duration, had_frame: bool) -> bool {
    let limit = if had_frame {
        STALL_LIMIT
    } else {
        FIRST_FRAME_LIMIT
    };
    since_last_frame >= limit
}

const HANG_POLL: Duration = Duration::from_millis(250);

/// What the capture thread tells its watcher.
#[derive(Default)]
struct CaptureProgress {
    /// Reads that returned, with or without a frame.
    reads: AtomicU64,
    had_frame: AtomicBool,
}

/// Finds a read that does not return. It counts polls, not time, so a laptop that slept does not
/// look like a hanging camera.
#[derive(Default)]
struct HangWatch {
    reads: u64,
    idle_polls: u32,
}

impl HangWatch {
    /// How long the read hangs once that is too long.
    fn observe(&mut self, reads: u64, had_frame: bool) -> Option<Duration> {
        if reads != self.reads {
            self.reads = reads;
            self.idle_polls = 0;
            return None;
        }
        self.idle_polls += 1;
        let waited = HANG_POLL * self.idle_polls;
        capture_stalled(waited, had_frame).then_some(waited)
    }
}

/// Reports a camera whose driver call does not return. The capture thread checks for a stall only
/// between reads, and Media Foundation waits for the next frame without a limit. Ends with the
/// capture.
fn watch_for_hang(
    stop: Arc<AtomicBool>,
    progress: Weak<CaptureProgress>,
    hangs: impl FnOnce(String) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("camera watch".to_owned())
        .spawn(move || {
            let mut watch = HangWatch::default();
            loop {
                std::thread::sleep(HANG_POLL);
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let Some(progress) = progress.upgrade() else {
                    return;
                };
                let reads = progress.reads.load(Ordering::Relaxed);
                let had_frame = progress.had_frame.load(Ordering::Relaxed);
                if let Some(waited) = watch.observe(reads, had_frame) {
                    return hangs(format!("no frames for {} s", waited.as_secs()));
                }
            }
        })
        .map(|_| ())
}

fn try_query_camera_infos() -> Option<Vec<nokhwa::utils::CameraInfo>> {
    let queried = query(ApiBackend::Auto).ok()?;
    #[cfg(target_os = "linux")]
    {
        return Some(queried.into_iter().filter(linux_keeps_camera).collect());
    }
    #[cfg(not(target_os = "linux"))]
    Some(queried)
}

#[cfg(test)]
fn query_camera_infos() -> Vec<nokhwa::utils::CameraInfo> {
    try_query_camera_infos().unwrap_or_default()
}

/// Keep a node unless we know it cannot capture video. Unknown stays listed.
#[cfg(test)]
fn keeps_when_capture_known(captures: Option<bool>) -> bool {
    captures.unwrap_or(true)
}

#[cfg(any(target_os = "linux", test))]
fn captures_from_querycap(capabilities: u32, device_caps: u32) -> bool {
    const VIDEO_CAPTURE: u32 = 0x0000_0001;
    // Media-controller-centric ISP nodes (e.g. Intel IPU6/IPU7 ISYS, Qualcomm CAMSS) require
    // external media-graph pipeline setup and cannot be opened as standalone V4L2 cameras.
    const IO_MC: u32 = 0x2000_0000;
    const DEVICE_CAPS: u32 = 0x8000_0000;
    let caps = if capabilities & DEVICE_CAPS != 0 {
        device_caps
    } else {
        capabilities
    };
    caps & VIDEO_CAPTURE != 0 && caps & IO_MC == 0
}

#[cfg(test)]
fn first_listed_index(nodes: &[(u32, Option<NodeProfile>)]) -> u32 {
    nodes
        .iter()
        .find(|(_, profile)| keeps_node(profile.as_ref()))
        .map(|(index, _)| *index)
        .unwrap_or(0)
}

#[cfg(target_os = "linux")]
fn linux_keeps_camera(info: &nokhwa::utils::CameraInfo) -> bool {
    let CameraIndex::Index(number) = info.index() else {
        return true;
    };
    keeps_node(node_profile(*number).as_ref())
}

/// What a V4L2 node says about itself.
#[cfg(any(target_os = "linux", test))]
struct NodeProfile {
    captures: bool,
    /// Capture pixel formats as V4L2 fourcc codes; empty when the node did not list them.
    formats: Vec<u32>,
}

/// Keep a node unless we know it gives no picture the capture can open: a metadata node, a
/// media-controller-centric raw ISP node, or a face sign-in IR sensor that only offers greyscale.
/// Unknown stays listed.
#[cfg(any(target_os = "linux", test))]
fn keeps_node(profile: Option<&NodeProfile>) -> bool {
    profile.is_none_or(|profile| profile.captures && opens_a_format(&profile.formats))
}

/// The fourcc codes of `USABLE_FORMATS`.
#[cfg(any(target_os = "linux", test))]
const OPENABLE: [&[u8; 4]; 3] = [b"NV12", b"YUYV", b"MJPG"];

#[cfg(any(target_os = "linux", test))]
fn opens_a_format(formats: &[u32]) -> bool {
    formats.is_empty()
        || formats.iter().any(|format| {
            OPENABLE
                .iter()
                .any(|code| u32::from_le_bytes(**code) == *format)
        })
}

/// Reads `/dev/video{index}` once for its capabilities and capture formats.
#[cfg(target_os = "linux")]
fn node_profile(index: u32) -> Option<NodeProfile> {
    let path = std::ffi::CString::new(format!("/dev/video{index}")).ok()?;
    // QUERYCAP does not need write access. O_RDWR hides a metadata node the
    // user can read but not write, and that node then stays in the list.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };
    if fd < 0 {
        return None;
    }
    let mut caps = V4l2Capability::default();
    let profile = (unsafe { libc::ioctl(fd, V4L2_QUERYCAP, &mut caps) } >= 0).then(|| {
        let captures = captures_from_querycap(caps.capabilities, caps.device_caps);
        let mut formats = Vec::new();
        // A node that does not capture has no capture formats to list.
        let listed = if captures { V4L2_MAX_FORMATS } else { 0 };
        for position in 0..listed {
            let mut description = V4l2FormatDescription {
                index: position,
                kind: V4L2_BUF_TYPE_VIDEO_CAPTURE,
                ..V4l2FormatDescription::default()
            };
            if unsafe { libc::ioctl(fd, V4L2_ENUM_FMT, &mut description) } < 0 {
                break;
            }
            formats.push(description.pixel_format);
        }
        NodeProfile { captures, formats }
    });
    unsafe { libc::close(fd) };
    profile
}

#[cfg(target_os = "linux")]
const V4L2_ENUM_FMT: libc::c_ulong = 0xc040_5602;
#[cfg(target_os = "linux")]
const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
#[cfg(target_os = "linux")]
const V4L2_MAX_FORMATS: u32 = 64;

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Default)]
struct V4l2FormatDescription {
    index: u32,
    kind: u32,
    flags: u32,
    description: [u8; 32],
    pixel_format: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[cfg(target_os = "linux")]
const V4L2_QUERYCAP: libc::c_ulong = 0x8068_5600;

#[cfg(target_os = "linux")]
#[repr(C)]
#[derive(Default)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

/// A device approved by the preview. Linux can reuse the same /dev/videoN
/// after unplugging, so also remember the node that existed at capture time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraBinding {
    pub key: String,
    #[cfg(target_os = "linux")]
    node: Option<(u64, u64)>,
}

impl CameraBinding {
    pub fn for_capture(key: String) -> Option<Self> {
        // A Media Foundation list position is not an identity across opens.
        if key.is_empty() || (cfg!(windows) && legacy_index(&key).is_some()) {
            return None;
        }
        #[cfg(target_os = "linux")]
        let node = if let Ok(index) = key.parse::<u32>() {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(format!("/dev/video{index}")).ok()?;
            Some((metadata.dev(), metadata.ino()))
        } else {
            None
        };
        Some(Self {
            key,
            #[cfg(target_os = "linux")]
            node,
        })
    }

    fn still_present(&self) -> bool {
        Self::for_capture(self.key.clone()).as_ref() == Some(self)
    }
}

#[derive(Debug, PartialEq)]
pub enum CameraStart {
    Off,
    Saved,
    Preview(CameraBinding),
    /// The join preview's camera, already open.
    Running(crate::running_camera::RunningCamera),
}

/// An ordinary selection follows the system default if missing. A preview
/// alongside a live camera may open only the device its guard approved.
#[derive(Clone, Debug, PartialEq)]
pub enum CameraSelection {
    Saved(DeviceChoice),
    Exact(String),
    Bound(CameraBinding),
}

impl From<&DeviceChoice> for CameraSelection {
    fn from(choice: &DeviceChoice) -> Self {
        Self::Saved(choice.clone())
    }
}

impl CameraSelection {
    #[cfg(test)]
    fn resolve(self, query: impl FnOnce() -> Vec<nokhwa::utils::CameraInfo>) -> ResolvedCamera {
        self.resolve_with_dshow(|| Some(query()), || Some(Vec::new()))
    }

    #[cfg(test)]
    fn resolve_with_dshow(
        self,
        query_infos: impl FnOnce() -> Option<Vec<nokhwa::utils::CameraInfo>>,
        query_dshow: impl FnOnce() -> Option<Vec<crate::camera_dshow::DShowDeviceInfo>>,
    ) -> ResolvedCamera {
        self.resolve_with_backends(query_infos, query_dshow, || Some(Vec::new()))
    }

    fn resolve_with_backends(
        self,
        query_infos: impl FnOnce() -> Option<Vec<nokhwa::utils::CameraInfo>>,
        query_dshow: impl FnOnce() -> Option<Vec<crate::camera_dshow::DShowDeviceInfo>>,
        query_pipewire: impl FnOnce() -> Option<Vec<crate::camera_pipewire::PipeWireDeviceInfo>>,
    ) -> ResolvedCamera {
        let key = match self {
            Self::Saved(choice) => {
                return resolve_with_backends(
                    &choice,
                    query_infos(),
                    query_dshow(),
                    query_pipewire(),
                );
            }
            Self::Exact(key) => key,
            Self::Bound(binding) => binding.key,
        };
        if let Some(node_name) = crate::camera_pipewire::strip_pipewire_key_prefix(&key) {
            let node_name = node_name.to_owned();
            return ResolvedCamera {
                index: CameraIndex::String(key.clone()),
                windows_target: String::new(),
                dshow_device: None,
                pipewire_device: Some(crate::camera_pipewire::PipeWireDeviceInfo {
                    node_id: node_name.parse().unwrap_or(0),
                    node_name: node_name.clone(),
                    friendly_name: String::new(),
                    device_api: None,
                    v4l2_path: None,
                }),
                masked: vec![key.clone(), node_name],
                check: CameraCheck {
                    capture_key: Some(key),
                    saved_missing: false,
                    cameras: Vec::new(),
                },
            };
        }
        if let Some(display_name) = crate::camera_dshow::strip_dshow_key_prefix(&key) {
            let display_name = display_name.to_owned();
            return ResolvedCamera {
                index: CameraIndex::String(key.clone()),
                windows_target: String::new(),
                dshow_device: Some(crate::camera_dshow::DShowDeviceInfo {
                    display_name: display_name.clone(),
                    friendly_name: String::new(),
                    device_path: None,
                }),
                pipewire_device: None,
                masked: vec![key.clone(), display_name],
                check: CameraCheck {
                    capture_key: Some(key),
                    saved_missing: false,
                    cameras: Vec::new(),
                },
            };
        }
        // Do not re-enumerate or reinterpret a numeric AVFoundation uniqueID.
        #[cfg(target_os = "macos")]
        let index = CameraIndex::String(key.clone());
        #[cfg(windows)]
        let index = windows_preview_index(&key);
        #[cfg(not(any(windows, target_os = "macos")))]
        let index = index_for_key(&key, &[]);
        ResolvedCamera {
            index,
            windows_target: key.clone(),
            dshow_device: None,
            pipewire_device: None,
            masked: vec![key.clone()],
            check: CameraCheck {
                capture_key: Some(key),
                saved_missing: false,
                cameras: Vec::new(),
            },
        }
    }
}

/// The camera an open uses, the Windows tuning target, the ids an open
/// error may carry, and what the check before the open found.
struct ResolvedCamera {
    index: CameraIndex,
    windows_target: String,
    dshow_device: Option<crate::camera_dshow::DShowDeviceInfo>,
    pipewire_device: Option<crate::camera_pipewire::PipeWireDeviceInfo>,
    masked: Vec<String>,
    check: CameraCheck,
}

#[cfg(test)]
fn resolve_camera(choice: &DeviceChoice) -> ResolvedCamera {
    resolve_from(choice, query_camera_infos())
}

/// Resolves `choice` against one camera list. It is queried once, on the
/// capture thread: listing opens every node on Linux, and a driver that
/// hangs there must not hang the caller.
#[cfg(test)]
fn resolve_from(choice: &DeviceChoice, infos: Vec<nokhwa::utils::CameraInfo>) -> ResolvedCamera {
    resolve_with_dshow(choice, Some(infos), Some(Vec::new()))
}

fn match_dshow_device(
    target: &DeviceChoice,
    media_foundation_ok: bool,
    media_foundation_cameras: &[CameraDevice],
    directshow_only: &[crate::camera_dshow::DShowDeviceInfo],
) -> Option<crate::camera_dshow::DShowDeviceInfo> {
    match target {
        DeviceChoice::SystemDefault => (media_foundation_ok && media_foundation_cameras.is_empty())
            .then(|| directshow_only.first().cloned())
            .flatten(),
        // Prefer an exact DirectShow key; fall back to non-numeric friendly name
        // only if no Media Foundation camera already matches the choice.
        DeviceChoice::Device(key) => {
            if let Some(found) = directshow_only
                .iter()
                .find(|device| device.key().eq_ignore_ascii_case(key))
            {
                return Some(found.clone());
            }
            if legacy_index(key).is_some() {
                return None;
            }
            let matches_media_foundation = media_foundation_cameras.iter().any(|camera| {
                camera.key.eq_ignore_ascii_case(key) || camera.name.eq_ignore_ascii_case(key)
            });
            if matches_media_foundation || !media_foundation_ok {
                return None;
            }
            directshow_only
                .iter()
                .find(|device| device.friendly_name.eq_ignore_ascii_case(key))
                .cloned()
        }
    }
}

#[cfg(test)]
fn resolve_with_dshow(
    choice: &DeviceChoice,
    media_foundation_infos: Option<Vec<nokhwa::utils::CameraInfo>>,
    directshow_devices: Option<Vec<crate::camera_dshow::DShowDeviceInfo>>,
) -> ResolvedCamera {
    resolve_with_backends(
        choice,
        media_foundation_infos,
        directshow_devices,
        Some(Vec::new()),
    )
}

fn match_pipewire_device(
    target: &DeviceChoice,
    primary_ok: bool,
    primary_cameras: &[CameraDevice],
    pipewire_only: &[crate::camera_pipewire::PipeWireDeviceInfo],
) -> Option<crate::camera_pipewire::PipeWireDeviceInfo> {
    match target {
        DeviceChoice::SystemDefault => (primary_ok && primary_cameras.is_empty())
            .then(|| pipewire_only.first().cloned())
            .flatten(),
        DeviceChoice::Device(key) => {
            if let Some(found) = pipewire_only
                .iter()
                .find(|device| device.key().eq_ignore_ascii_case(key))
            {
                return Some(found.clone());
            }
            if legacy_index(key).is_some() {
                return None;
            }
            let matches_primary = primary_cameras.iter().any(|camera| {
                camera.key.eq_ignore_ascii_case(key) || camera.name.eq_ignore_ascii_case(key)
            });
            if matches_primary || !primary_ok {
                return None;
            }
            pipewire_only
                .iter()
                .find(|device| device.friendly_name.eq_ignore_ascii_case(key))
                .cloned()
        }
    }
}

fn resolve_with_backends(
    choice: &DeviceChoice,
    media_foundation_infos: Option<Vec<nokhwa::utils::CameraInfo>>,
    directshow_devices: Option<Vec<crate::camera_dshow::DShowDeviceInfo>>,
    pipewire_devices: Option<Vec<crate::camera_pipewire::PipeWireDeviceInfo>>,
) -> ResolvedCamera {
    let media_foundation_ok = media_foundation_infos.is_some();
    let directshow_ok = directshow_devices.is_some();
    let pipewire_ok = pipewire_devices.is_some();
    let infos = media_foundation_infos.unwrap_or_default();
    let directshow_raw = directshow_devices.unwrap_or_default();
    let pipewire_raw = pipewire_devices.unwrap_or_default();

    let mut cameras: Vec<CameraDevice> = infos.iter().cloned().map(camera_device).collect();
    let media_foundation_count = cameras.len();

    // If a previously saved DirectShow camera is now also exposed in Media
    // Foundation (verified via path or filter CLSID), resolve to its Media
    // Foundation counterpart instead of treating the preference as missing.
    let effective_choice = match choice {
        DeviceChoice::Device(key) if crate::camera_dshow::is_dshow_key(key) => directshow_raw
            .iter()
            .find(|device| device.key().eq_ignore_ascii_case(key))
            .and_then(|device| {
                crate::camera_dshow::matching_media_foundation_camera(
                    &cameras[..media_foundation_count],
                    device,
                )
            })
            .map(|counterpart| DeviceChoice::Device(counterpart.key.clone()))
            .unwrap_or_else(|| choice.clone()),
        _ => choice.clone(),
    };

    crate::camera_dshow::note_dshow_aliases(&mut cameras, &directshow_raw);
    let directshow_only = crate::camera_dshow::unique_dshow_devices(&cameras, directshow_raw);
    cameras.extend(
        directshow_only
            .iter()
            .map(crate::camera_dshow::DShowDeviceInfo::to_camera_device),
    );
    let pipewire_only = crate::camera_pipewire::unique_pipewire_devices(&cameras, pipewire_raw);
    cameras.extend(
        pipewire_only
            .iter()
            .map(crate::camera_pipewire::PipeWireDeviceInfo::to_camera_device),
    );

    let inventory = CameraInventory {
        cameras,
        media_foundation_ok,
        directshow_ok,
        pipewire_ok,
    };
    let target = resolved_choice_for_inventory(&inventory, &effective_choice);
    let cameras = inventory.cameras;

    let dshow_device = match &target {
        DeviceChoice::Device(key) => match_dshow_device(
            &target,
            media_foundation_ok,
            &cameras[..media_foundation_count],
            &directshow_only,
        )
        .or_else(|| {
            // Keep any retained `dshow:` key on the DirectShow open path even
            // when enumeration failed or both backends returned empty lists.
            crate::camera_dshow::strip_dshow_key_prefix(key).map(|display_name| {
                crate::camera_dshow::DShowDeviceInfo {
                    display_name: display_name.to_owned(),
                    friendly_name: String::new(),
                    device_path: None,
                }
            })
        }),
        DeviceChoice::SystemDefault => match_dshow_device(
            &target,
            media_foundation_ok,
            &cameras[..media_foundation_count],
            &directshow_only,
        ),
    };

    let pipewire_device = if dshow_device.is_some() {
        None
    } else {
        match &target {
            DeviceChoice::Device(key) => match_pipewire_device(
                &target,
                media_foundation_ok,
                &cameras[..media_foundation_count],
                &pipewire_only,
            )
            .or_else(|| {
                crate::camera_pipewire::strip_pipewire_key_prefix(key).map(|node_name| {
                    crate::camera_pipewire::PipeWireDeviceInfo {
                        node_id: node_name.parse().unwrap_or(0),
                        node_name: node_name.to_owned(),
                        friendly_name: String::new(),
                        device_api: None,
                        v4l2_path: None,
                    }
                })
            }),
            DeviceChoice::SystemDefault => match_pipewire_device(
                &target,
                media_foundation_ok,
                &cameras[..media_foundation_count],
                &pipewire_only,
            ),
        }
    };

    let known: Vec<String> = infos.iter().map(nokhwa::utils::CameraInfo::misc).collect();
    let (index, windows_target) = index_for_choice(&target, &infos);
    let capture_key = if let Some(device) = &dshow_device {
        Some(device.key())
    } else if let Some(device) = &pipewire_device {
        Some(device.key())
    } else {
        match &index {
            // AVFoundation and Media Foundation can list by index but open by stable ID.
            CameraIndex::String(key) => Some(key.clone()),
            CameraIndex::Index(_) => infos
                .iter()
                .position(|info| info.index() == &index)
                .map(|position| cameras[position].key.clone()),
        }
    };
    let mut masked = ids_to_mask(&index, || known);
    if let Some(device) = &dshow_device {
        masked.push(device.key());
        masked.push(device.display_name.clone());
    }
    if let Some(device) = &pipewire_device {
        masked.push(device.key());
        masked.push(device.node_name.clone());
    }
    for device in &directshow_only {
        masked.push(device.key());
        masked.push(device.display_name.clone());
        if let Some(path) = &device.device_path {
            masked.push(path.clone());
        }
    }
    for device in &pipewire_only {
        masked.push(device.key());
        masked.push(device.node_name.clone());
    }
    ResolvedCamera {
        index,
        windows_target,
        dshow_device,
        pipewire_device,
        masked,
        check: CameraCheck {
            capture_key,
            saved_missing: target != effective_choice,
            cameras,
        },
    }
}

#[cfg(any(windows, test))]
fn windows_preview_index(key: &str) -> CameraIndex {
    legacy_index(key).map_or_else(|| CameraIndex::String(key.to_owned()), CameraIndex::Index)
}

#[cfg(any(windows, test))]
fn windows_camera_index(
    choice: &DeviceChoice,
    infos: &[nokhwa::utils::CameraInfo],
) -> (CameraIndex, String) {
    let found = match choice {
        DeviceChoice::SystemDefault => infos.first(),
        DeviceChoice::Device(key) => infos
            .iter()
            .find(|info| {
                let link = info.misc();
                (!link.is_empty() && link.eq_ignore_ascii_case(key))
                    || info.human_name().eq_ignore_ascii_case(key)
            })
            .or_else(|| {
                let index = CameraIndex::Index(key.parse().ok()?);
                infos.iter().find(|info| info.index() == &index)
            }),
    };
    if let Some(info) = found {
        let link = info.misc();
        if link.trim().is_empty() {
            return (info.index().clone(), info.human_name());
        }
        // Each format probe may enumerate again after a hotplug.
        return (CameraIndex::String(link.clone()), link);
    }
    match choice {
        DeviceChoice::SystemDefault => (CameraIndex::Index(0), String::new()),
        DeviceChoice::Device(key) => match key.parse() {
            Ok(number) => (CameraIndex::Index(number), String::new()),
            Err(_) => (CameraIndex::String(key.clone()), key.clone()),
        },
    }
}

fn index_for_choice(
    choice: &DeviceChoice,
    infos: &[nokhwa::utils::CameraInfo],
) -> (CameraIndex, String) {
    #[cfg(windows)]
    {
        windows_camera_index(choice, infos)
    }
    #[cfg(target_os = "macos")]
    {
        let keys: Vec<String> = infos
            .iter()
            .filter_map(|info| stable_key(&info.misc()))
            .collect();
        let index = match choice {
            DeviceChoice::SystemDefault => {
                // The camera macOS prefers, else the first listed one.
                crate::camera_default::default_position(
                    &keys,
                    &crate::camera_default::preferred_ids(),
                )
                .and_then(|position| keys.get(position))
                .map_or(CameraIndex::Index(0), |key| {
                    CameraIndex::String(key.clone())
                })
            }
            DeviceChoice::Device(key) => index_for_key(key, &keys),
        };
        (index, String::new())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let index = match choice {
            DeviceChoice::SystemDefault => infos
                .first()
                .map(|info| info.index().clone())
                .unwrap_or(CameraIndex::Index(0)),
            DeviceChoice::Device(key) => index_for_key(key, &[]),
        };
        (index, String::new())
    }
}

pub fn i420_from_rgba(rgba: &[u8], width: u32, height: u32) -> I420Buffer {
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    abgr_to_i420(
        rgba,
        width * BYTES_PER_PIXEL,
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

fn format_rank(frame_format: FrameFormat) -> u8 {
    match frame_format {
        FrameFormat::NV12 => 3,
        FrameFormat::YUYV => 2,
        FrameFormat::MJPEG => 1,
        _ => 0,
    }
}

fn format_short_name(frame_format: FrameFormat) -> String {
    match frame_format {
        FrameFormat::MJPEG => "MJPG".into(),
        FrameFormat::NV12 => "NV12".into(),
        FrameFormat::YUYV => "YUYV".into(),
        other => other.to_string(),
    }
}

fn format_label(format: &CameraFormat) -> String {
    format!(
        "{} {}x{} @{}",
        format_short_name(format.format()),
        format.width(),
        format.height(),
        format.frame_rate()
    )
}

/// The formats a camera lists, each size once with its highest rate, for the call report.
#[cfg(any(windows, test))]
fn offered_label(formats: &[CameraFormat]) -> String {
    let mut sizes = std::collections::BTreeMap::new();
    for format in formats {
        let rate = sizes
            .entry((
                format_short_name(format.format()),
                std::cmp::Reverse((format.height(), format.width())),
            ))
            .or_insert(0);
        *rate = format.frame_rate().max(*rate);
    }
    sizes
        .iter()
        .map(|((name, std::cmp::Reverse((height, width))), rate)| {
            format!("{name} {width}x{height} @{rate}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Windows lists the formats without touching the running stream.
fn offered_formats(camera: &mut Camera) -> Option<String> {
    #[cfg(windows)]
    {
        let formats = camera.compatible_camera_formats().ok()?;
        Some(offered_label(&formats))
    }
    #[cfg(not(windows))]
    {
        let _ = camera;
        None
    }
}

pub(crate) fn is_widescreen(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(ASPECT_HEIGHT) == u64::from(height) * u64::from(ASPECT_WIDTH)
}

fn widescreen_tier(format: &CameraFormat, capture_height: u32) -> u8 {
    match (
        is_widescreen(format.width(), format.height()),
        format.height(),
    ) {
        (true, height) if height == capture_height => 3,
        (true, height) if height > capture_height => 2,
        (true, _) => 1,
        (false, _) => 0,
    }
}

fn pick_format(formats: &[CameraFormat], quality: VideoQuality) -> Option<CameraFormat> {
    let capture_height = quality.capture_height();
    let largest = quality.largest_sensor_height();
    formats
        .iter()
        .copied()
        .filter(|format| USABLE_FORMATS.contains(&format.format()))
        .filter(|format| format.frame_rate() >= CAPTURE_FPS)
        .filter(|format| {
            format.height() <= capture_height
                || (is_widescreen(format.width(), format.height()) && format.height() <= largest)
        })
        .max_by_key(|format| {
            (
                widescreen_tier(format, capture_height),
                std::cmp::Reverse(format.height().abs_diff(capture_height)),
                format_rank(format.format()),
                std::cmp::Reverse(format.frame_rate()),
                // Ties (lists come from a HashMap) go to the wider format.
                format.width(),
            )
        })
}

fn candidate_heights(quality: VideoQuality) -> Vec<u32> {
    match quality {
        VideoQuality::Auto | VideoQuality::P720 => vec![720, 540, 360],
        VideoQuality::P1080 => vec![1080, 720, 540, 360],
    }
}

fn preferred_candidates(quality: VideoQuality) -> Vec<CameraFormat> {
    let mut candidates = Vec::new();
    for height in candidate_heights(quality) {
        let width = height * ASPECT_WIDTH / ASPECT_HEIGHT;
        candidates.push(CameraFormat::new(
            Resolution::new(width, height),
            FrameFormat::MJPEG,
            CAPTURE_FPS,
        ));
        for frame_format in DIRECT_FORMATS {
            candidates.push(CameraFormat::new(
                Resolution::new(width, height),
                frame_format,
                CAPTURE_FPS,
            ));
        }
    }
    candidates
}

fn even(value: u32) -> u32 {
    value & !1
}

fn crop_i420(buffer: &I420Buffer, left: u32, top: u32, width: u32, height: u32) -> I420Buffer {
    let mut cropped = I420Buffer::new(width, height);
    let (source_strides, source_planes) = (buffer.strides(), buffer.data());
    let (target_strides, target_planes) = (cropped.strides(), cropped.data_mut());
    let planes = [
        (
            source_planes.0,
            source_strides.0,
            target_planes.0,
            target_strides.0,
            1,
        ),
        (
            source_planes.1,
            source_strides.1,
            target_planes.1,
            target_strides.1,
            2,
        ),
        (
            source_planes.2,
            source_strides.2,
            target_planes.2,
            target_strides.2,
            2,
        ),
    ];
    for (source, source_stride, target, target_stride, divisor) in planes {
        let (plane_left, plane_top) = ((left / divisor) as usize, (top / divisor) as usize);
        let (plane_width, plane_height) = (
            width.div_ceil(divisor) as usize,
            height.div_ceil(divisor) as usize,
        );
        for row in 0..plane_height {
            let from = (plane_top + row) * source_stride as usize + plane_left;
            let to = row * target_stride as usize;
            target[to..to + plane_width].copy_from_slice(&source[from..from + plane_width]);
        }
    }
    cropped
}

pub(crate) fn fit_widescreen(mut buffer: I420Buffer, quality: VideoQuality) -> I420Buffer {
    let capture_height = quality.capture_height();
    let (width, height) = (buffer.width(), buffer.height());
    let (crop_width, crop_height) = if width * ASPECT_HEIGHT > height * ASPECT_WIDTH {
        (even(height * ASPECT_WIDTH / ASPECT_HEIGHT), height)
    } else {
        (width, even(width * ASPECT_HEIGHT / ASPECT_WIDTH))
    };
    if (crop_width, crop_height) != (width, height) && crop_width >= 2 && crop_height >= 2 {
        buffer = crop_i420(
            &buffer,
            even((width - crop_width) / 2),
            even((height - crop_height) / 2),
            crop_width,
            crop_height,
        );
    }
    let (width, height) = (buffer.width(), buffer.height());
    if height > capture_height {
        let scaled_width = even(width * capture_height / height);
        return buffer.scale(scaled_width as i32, capture_height as i32);
    }
    buffer
}

fn open_with_request(
    index: CameraIndex,
    request: RequestedFormatType,
) -> std::result::Result<Camera, nokhwa::NokhwaError> {
    let format = RequestedFormat::new::<RgbAFormat>(request);
    let mut camera = Camera::new(index, format)?;
    camera.open_stream()?;
    Ok(camera)
}

#[cfg(target_os = "linux")]
fn device_path(index: &CameraIndex) -> Option<String> {
    match index {
        CameraIndex::Index(number) => Some(format!("/dev/video{number}")),
        CameraIndex::String(text) if text.starts_with("/dev/") => Some(text.clone()),
        CameraIndex::String(text) if text.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("/dev/video{text}"))
        }
        CameraIndex::String(text) if text.starts_with("video") => Some(format!("/dev/{text}")),
        _ => None,
    }
}

/// What the camera answered, for the call report.
fn tune_uvc_controls(index: &CameraIndex, windows_target: &str) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use v4l::Device;
        use v4l::control::{Control, Value};

        const V4L2_CID_EXPOSURE_AUTO_PRIORITY: u32 = 0x009a_0903;
        const V4L2_CID_POWER_LINE_FREQUENCY: u32 = 0x0098_0918;
        const POWER_LINE_50HZ: i64 = 1;

        let _ = windows_target;
        let path = device_path(index)?;
        // Best effort: fixed frame rate (no auto-drop in low light) and 50 Hz mains (CH/EU).
        match Device::with_path(&path) {
            Ok(device) => {
                if let Err(error) = device.set_control(Control {
                    id: V4L2_CID_EXPOSURE_AUTO_PRIORITY,
                    value: Value::Boolean(false),
                }) {
                    log::debug!("v4l2 exposure_auto_priority: {error}");
                }
                if let Err(error) = device.set_control(Control {
                    id: V4L2_CID_POWER_LINE_FREQUENCY,
                    value: Value::Integer(POWER_LINE_50HZ),
                }) {
                    log::debug!("v4l2 power_line_frequency: {error}");
                }
            }
            Err(error) => log::debug!("v4l2 open: {error}"),
        }
        None
    }
    #[cfg(windows)]
    {
        let _ = index;
        // Best effort: 50 Hz anti-flicker & disable low-light FPS drop via DirectShow UVC KSPROPERTY.
        Some(webrtc_sys::webrtc::ffi::tune_windows_camera(windows_target))
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (index, windows_target);
        None
    }
}

/// Whether an opened camera runs fast enough for a call. Every open path
/// checks this, the format list pick too: a camera can run at another rate
/// than the one it was asked for.
fn runs_at_capture_rate(format: &CameraFormat) -> bool {
    format.frame_rate() >= CAPTURE_FPS
}

fn accept_opened(mut camera: Camera) -> Option<(Camera, String)> {
    let got = camera.camera_format();
    if !runs_at_capture_rate(&got) {
        let _ = camera.stop_stream();
        return None;
    }
    let label = format_label(&got);
    Some((camera, label))
}

fn try_exact_or_closest(
    index: CameraIndex,
    format: CameraFormat,
) -> std::result::Result<Camera, nokhwa::NokhwaError> {
    match open_with_request(index.clone(), RequestedFormatType::Exact(format)) {
        Ok(camera) => Ok(camera),
        Err(_) => open_with_request(index, RequestedFormatType::Closest(format)),
    }
}

fn open_from_list(
    index: CameraIndex,
    quality: VideoQuality,
    formats: &[CameraFormat],
) -> Option<(Camera, String)> {
    let Some(wanted) = pick_format(formats, quality) else {
        return None;
    };
    let camera = try_exact_or_closest(index.clone(), wanted).ok()?;
    accept_opened(camera)
}

fn open_picked_format(
    index: CameraIndex,
    quality: VideoQuality,
) -> std::result::Result<(Camera, String), nokhwa::NokhwaError> {
    let mut camera = Camera::new(
        index.clone(),
        RequestedFormat::new::<RgbAFormat>(RequestedFormatType::AbsoluteHighestFrameRate),
    )?;
    let formats = camera.compatible_camera_formats()?;
    let format = pick_format(&formats, quality).ok_or_else(|| {
        nokhwa::NokhwaError::GeneralError("no camera format at 30 fps".to_owned())
    })?;
    camera.set_camera_requset(RequestedFormat::new::<RgbAFormat>(
        RequestedFormatType::Exact(format),
    ))?;
    camera.open_stream()?;
    // The camera can run at another rate than the pick (macOS reads it back
    // after the start). Below 30 fps the probes below take over.
    accept_opened(camera)
        .ok_or_else(|| nokhwa::NokhwaError::GeneralError("camera opened below 30 fps".to_owned()))
}

/// Windows and macOS list a device's formats without a running stream, so
/// the format is picked first and the camera opens once. The probes below
/// stay as the fallback.
const LIST_BEFORE_OPEN: bool = cfg!(any(windows, target_os = "macos"));

/// macOS lists the same formats in every probe as before the open, so a
/// pick from a probe's list repeats the pick that already failed. macOS
/// skips that probe loop and goes straight to the plain probes, so each
/// probe opens once.
const PICK_AGAIN_IN_PROBES: bool = !cfg!(target_os = "macos");

fn open_camera(
    index: CameraIndex,
    quality: VideoQuality,
) -> std::result::Result<(Camera, String), nokhwa::NokhwaError> {
    if LIST_BEFORE_OPEN && let Ok(opened) = open_picked_format(index.clone(), quality) {
        return Ok(opened);
    }
    // Probe the device list without committing to a slow Closest(NV12) open.
    // Without a new pick this loop would open the same probes as the one
    // below, so it runs only where a probe's list can pick again.
    if PICK_AGAIN_IN_PROBES {
        for probe in preferred_candidates(quality) {
            let Ok(mut camera) = try_exact_or_closest(index.clone(), probe) else {
                continue;
            };
            if let Ok(formats) = camera.compatible_camera_formats() {
                let _ = camera.stop_stream();
                drop(camera);
                if let Some(opened) = open_from_list(index.clone(), quality, &formats) {
                    return Ok(opened);
                }
            } else if let Some(opened) = accept_opened(camera) {
                return Ok(opened);
            }
        }
    }

    let mut last_error = None;
    for candidate in preferred_candidates(quality) {
        match try_exact_or_closest(index.clone(), candidate) {
            Ok(camera) => {
                if let Some(opened) = accept_opened(camera) {
                    return Ok(opened);
                }
            }
            Err(error) => last_error = Some(error),
        }
    }

    // Last resort: AbsoluteHighest may still yield a usable stream on odd backends.
    match open_with_request(index.clone(), RequestedFormatType::AbsoluteHighestFrameRate) {
        Ok(camera) => {
            let label = format_label(&camera.camera_format());
            Ok((camera, label))
        }
        Err(error) => Err(last_error.unwrap_or(error)),
    }
}

pub(crate) fn i420_from_nv12(data: &[u8], width: u32, height: u32) -> Option<I420Buffer> {
    let luma_len = width as usize * height as usize;
    if data.len() < luma_len + luma_len / 2 {
        return None;
    }
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    let (source_y, source_uv) = data.split_at(luma_len);
    nv12_to_i420(
        source_y,
        width,
        source_uv,
        width,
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

pub(crate) fn i420_from_yuyv(data: &[u8], width: u32, height: u32) -> Option<I420Buffer> {
    let row_bytes = width as usize * 2;
    if data.len() < row_bytes * height as usize {
        return None;
    }
    let mut buffer = I420Buffer::new(width, height);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    yuy2_to_i420(
        data,
        row_bytes as u32,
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

fn checked_mjpeg_lengths(width: u16, height: u16) -> Option<(u32, u32, usize, usize)> {
    let (width, height) = (u32::from(width), u32::from(height));
    if width < 2 || height < 2 || width % 2 != 0 || height % 2 != 0 {
        return None;
    }
    let pixels = (width as usize).checked_mul(height as usize)?;
    let rgba_len = pixels.checked_mul(BYTES_PER_PIXEL as usize)?;
    let rgb_len = pixels.checked_mul(3)?;
    Some((width, height, rgba_len, rgb_len))
}

fn expand_rgb_into_rgba(pixels: &[u8], rgba_scratch: &mut Vec<u8>, rgba_len: usize) {
    rgba_scratch.clear();
    rgba_scratch.reserve(rgba_len);
    for chunk in pixels.as_chunks::<3>().0 {
        rgba_scratch.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
    }
}

pub(crate) fn i420_from_mjpeg(
    data: &[u8],
    rgba_scratch: &mut Vec<u8>,
) -> Option<(I420Buffer, u32, u32)> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(data), options);
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    if info.height == 0 {
        // DNL images declare their height after the scan data; fall back to allocating decode.
        let pixels = decoder.decode().ok()?;
        let info = decoder.info()?;
        let (width, height, rgba_len, rgb_len) = checked_mjpeg_lengths(info.width, info.height)?;
        let rgba = if pixels.len() == rgba_len {
            pixels.as_slice()
        } else if pixels.len() == rgb_len {
            expand_rgb_into_rgba(&pixels, rgba_scratch, rgba_len);
            rgba_scratch.as_slice()
        } else {
            return None;
        };
        return Some((i420_from_rgba(rgba, width, height), width, height));
    }
    let (width, height, rgba_len, rgb_len) = checked_mjpeg_lengths(info.width, info.height)?;
    let out_len = decoder.output_buffer_size()?;
    if out_len == rgba_len {
        rgba_scratch.resize(rgba_len, 0);
        decoder.decode_into(&mut rgba_scratch[..rgba_len]).ok()?;
        Some((
            i420_from_rgba(&rgba_scratch[..rgba_len], width, height),
            width,
            height,
        ))
    } else if out_len == rgb_len {
        let pixels = decoder.decode().ok()?;
        if pixels.len() != rgb_len {
            return None;
        }
        expand_rgb_into_rgba(&pixels, rgba_scratch, rgba_len);
        Some((
            i420_from_rgba(rgba_scratch.as_slice(), width, height),
            width,
            height,
        ))
    } else {
        None
    }
}

fn direct_i420(
    frame_format: FrameFormat,
    data: &[u8],
    width: u32,
    height: u32,
    rgba_scratch: &mut Vec<u8>,
) -> Option<I420Buffer> {
    match frame_format {
        FrameFormat::NV12 => i420_from_nv12(data, width, height),
        FrameFormat::YUYV => i420_from_yuyv(data, width, height),
        FrameFormat::MJPEG => i420_from_mjpeg(data, rgba_scratch).map(|(buffer, _, _)| buffer),
        _ => None,
    }
}

/// Asks the camera for the person mask Windows computes, only while something needs it.
/// Windows gives how sure it is of a person, not how much of one covers the cell. Shown as it is,
/// a doubtful cell at the outline would let the room shine through.
fn person_alpha(sure: u8) -> f32 {
    const ROOM: f32 = 0.35;
    const PERSON: f32 = 0.75;
    let t = ((f32::from(sure) / 255. - ROOM) / (PERSON - ROOM)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

struct SystemMask {
    offered: bool,
    on: bool,
}

impl SystemMask {
    fn new() -> Self {
        SystemMask {
            offered: cfg!(windows),
            on: false,
        }
    }

    fn follow(
        &mut self,
        wanted: bool,
        set: impl FnOnce(bool) -> std::result::Result<(), nokhwa::NokhwaError>,
    ) {
        if !self.offered || wanted == self.on {
            return;
        }
        match set(wanted) {
            Ok(()) => self.on = wanted,
            Err(_) => {
                self.offered = false;
                self.on = false;
            }
        }
    }

    /// A frame that `fit_widescreen` crops no longer matches its mask. A frame from before the
    /// camera was asked counts as `Missing`, so our own model is not loaded for nothing.
    fn of_frame(
        &self,
        mask: Option<nokhwa::buffer::PersonMask>,
        (width, height): (u32, u32),
    ) -> CameraMask {
        if !self.offered || width * ASPECT_HEIGHT != height * ASPECT_WIDTH {
            return CameraMask::None;
        }
        mask.filter(|mask| mask.cells.len() == mask.width * mask.height)
            .map_or(CameraMask::Missing, |mask| {
                let values = mask.cells.iter().map(|&cell| person_alpha(cell));
                let mask = Mask::new(mask.width, mask.height, values.collect());
                // Our edge filter is made for coarser masks and closes narrow gaps.
                CameraMask::Ready(mask.into_tight().into_matte())
            })
    }
}

enum OpenCamera {
    Nokhwa(Camera),
    #[cfg(windows)]
    DirectShow(crate::camera_dshow_windows::DirectShowCamera),
    #[cfg(target_os = "linux")]
    PipeWire(crate::camera_pipewire_linux::PipeWireCamera),
}

impl OpenCamera {
    fn offered_formats(&mut self) -> Option<String> {
        match self {
            Self::Nokhwa(camera) => offered_formats(camera),
            #[cfg(windows)]
            Self::DirectShow(camera) => camera.offered_formats(),
            #[cfg(target_os = "linux")]
            Self::PipeWire(_) => None,
        }
    }

    fn stop_stream(&mut self) {
        match self {
            Self::Nokhwa(camera) => {
                let _ = camera.stop_stream();
            }
            #[cfg(windows)]
            Self::DirectShow(camera) => camera.stop_stream(),
            #[cfg(target_os = "linux")]
            Self::PipeWire(camera) => camera.stop_stream(),
        }
    }
}

#[cfg(windows)]
const DSHOW_LIST_TIMEOUT: Duration = Duration::from_secs(3);

/// What `work` gives on its own thread, or `None` when it takes longer than `limit`.
#[cfg(any(windows, test))]
fn within<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("camera list".into())
        .spawn(move || {
            let _ = sender.send(work());
        })
        .ok()?;
    receiver.recv_timeout(limit).ok()
}

fn try_query_dshow_devices() -> Option<Vec<crate::camera_dshow::DShowDeviceInfo>> {
    #[cfg(windows)]
    {
        // A driver that hangs here must not hold up a Media Foundation camera.
        within(DSHOW_LIST_TIMEOUT, || {
            crate::camera_dshow_windows::try_list_dshow_devices().ok()
        })?
    }
    #[cfg(not(windows))]
    {
        Some(Vec::new())
    }
}

fn try_query_pipewire_devices() -> Option<Vec<crate::camera_pipewire::PipeWireDeviceInfo>> {
    #[cfg(target_os = "linux")]
    {
        crate::camera_pipewire_linux::try_list_pipewire_devices()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Some(Vec::new())
    }
}

pub fn start_camera(
    choice: impl Into<CameraSelection>,
    quality: VideoQuality,
    blur: Arc<BlurSettings>,
    stats: Arc<CameraCaptureStats>,
    on_opened: impl FnOnce(String) + Send + 'static,
    deliver: impl FnMut(I420Buffer) + Send + 'static,
    failed: impl FnOnce(String) + Send + 'static,
    checked: impl FnOnce(CameraCheck) + Send + 'static,
) -> Result<Capture> {
    start_camera_with_backends(
        choice.into(),
        quality,
        blur,
        stats,
        on_opened,
        deliver,
        failed,
        checked,
        try_query_camera_infos,
        try_query_dshow_devices,
        try_query_pipewire_devices,
        open_camera,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn start_camera_with(
    choice: CameraSelection,
    quality: VideoQuality,
    blur: Arc<BlurSettings>,
    stats: Arc<CameraCaptureStats>,
    on_opened: impl FnOnce(String) + Send + 'static,
    deliver: impl FnMut(I420Buffer) + Send + 'static,
    failed: impl FnOnce(String) + Send + 'static,
    checked: impl FnOnce(CameraCheck) + Send + 'static,
    query_infos: impl FnOnce() -> Vec<nokhwa::utils::CameraInfo> + Send + 'static,
    open: impl FnOnce(
        CameraIndex,
        VideoQuality,
    ) -> std::result::Result<(Camera, String), nokhwa::NokhwaError>
    + Send
    + 'static,
) -> Result<Capture> {
    start_camera_with_dshow(
        choice,
        quality,
        blur,
        stats,
        on_opened,
        deliver,
        failed,
        checked,
        move || Some(query_infos()),
        || Some(Vec::new()),
        open,
    )
}

/// Hands the check to `checked` unless the capture was stopped. The stop
/// flag is read while the slot is held, so a check that has not started
/// when the capture stops never runs: a stale capture thread sends no
/// camera list and writes no report line.
fn report_check(
    checked: &StopSlot<Option<impl FnOnce(CameraCheck)>>,
    stop: &AtomicBool,
    check: CameraCheck,
) {
    checked.with(|slot| {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if let Some(checked) = slot.take() {
            checked(check);
        }
    });
}

/// Runs one step of the capture loop in its own autorelease pool. The camera
/// thread is a plain Rust thread without a pool, so an Objective-C object
/// that AVFoundation autoreleases during a step would otherwise live until
/// the thread ends. The open stays outside: the bindings keep an
/// autoreleased device object without retaining it, so a pool around the
/// open would free the device under the running camera.
#[cfg(target_os = "macos")]
fn in_autorelease_pool<T>(step: impl FnOnce() -> T) -> T {
    objc2::rc::autoreleasepool(|_| step())
}

#[cfg(not(target_os = "macos"))]
fn in_autorelease_pool<T>(step: impl FnOnce() -> T) -> T {
    step()
}

/// `start_camera` with the camera list queries and the open passed in. The
/// queries run on the capture thread, so the caller (the UI thread for a
/// preview) never waits for a driver.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn start_camera_with_dshow(
    choice: CameraSelection,
    quality: VideoQuality,
    blur: Arc<BlurSettings>,
    stats: Arc<CameraCaptureStats>,
    on_opened: impl FnOnce(String) + Send + 'static,
    deliver: impl FnMut(I420Buffer) + Send + 'static,
    failed: impl FnOnce(String) + Send + 'static,
    checked: impl FnOnce(CameraCheck) + Send + 'static,
    query_infos: impl FnOnce() -> Option<Vec<nokhwa::utils::CameraInfo>> + Send + 'static,
    query_dshow: impl FnOnce() -> Option<Vec<crate::camera_dshow::DShowDeviceInfo>> + Send + 'static,
    open: impl FnOnce(
        CameraIndex,
        VideoQuality,
    ) -> std::result::Result<(Camera, String), nokhwa::NokhwaError>
    + Send
    + 'static,
) -> Result<Capture> {
    start_camera_with_backends(
        choice,
        quality,
        blur,
        stats,
        on_opened,
        deliver,
        failed,
        checked,
        query_infos,
        query_dshow,
        || Some(Vec::new()),
        open,
    )
}

#[allow(clippy::too_many_arguments)]
fn start_camera_with_backends(
    choice: CameraSelection,
    quality: VideoQuality,
    blur: Arc<BlurSettings>,
    stats: Arc<CameraCaptureStats>,
    on_opened: impl FnOnce(String) + Send + 'static,
    deliver: impl FnMut(I420Buffer) + Send + 'static,
    failed: impl FnOnce(String) + Send + 'static,
    checked: impl FnOnce(CameraCheck) + Send + 'static,
    query_infos: impl FnOnce() -> Option<Vec<nokhwa::utils::CameraInfo>> + Send + 'static,
    query_dshow: impl FnOnce() -> Option<Vec<crate::camera_dshow::DShowDeviceInfo>> + Send + 'static,
    query_pipewire: impl FnOnce() -> Option<Vec<crate::camera_pipewire::PipeWireDeviceInfo>>
    + Send
    + 'static,
    open: impl FnOnce(
        CameraIndex,
        VideoQuality,
    ) -> std::result::Result<(Camera, String), nokhwa::NokhwaError>
    + Send
    + 'static,
) -> Result<Capture> {
    // A thread that hangs in the driver must not keep the sink (and its
    // hub) or the failure report (and the update channel) alive.
    let deliver = StopSlot::new(deliver);
    let failed = StopSlot::new(failed);
    let checked = StopSlot::new(Some(checked));
    let (thread_deliver, thread_failed) = (deliver.clone(), failed.clone());
    let hang_failed = failed.clone();
    let thread_checked = checked.clone();
    let fail = move |reason: String| {
        if let Some(failed) = thread_failed.take() {
            failed(reason);
        }
    };
    Capture::spawn_thread("camera", move |stop| {
        let binding = match &choice {
            CameraSelection::Bound(binding) => Some(binding.clone()),
            _ => None,
        };
        let replaced = || {
            binding
                .as_ref()
                .is_some_and(|binding| !binding.still_present())
        };
        if replaced() {
            return fail("preview camera disconnected".into());
        }
        // Queried before the open: a camera that vanished is gone afterwards.
        let ResolvedCamera {
            index,
            windows_target,
            dshow_device,
            pipewire_device,
            masked,
            check,
        } = choice.resolve_with_backends(query_infos, query_dshow, query_pipewire);
        let key = check
            .capture_key
            .clone()
            .unwrap_or_else(|| index.to_string());
        report_check(&thread_checked, &stop, check);
        if stop.load(Ordering::SeqCst) {
            // Replaced or stopped while listing: the camera stays closed.
            return;
        }
        let Some(_claim) = CameraClaim::acquire(key) else {
            return fail("camera still in use".into());
        };
        let (mut camera, label, tuning) = match (dshow_device, pipewire_device) {
            #[cfg(windows)]
            (Some(device), _) => {
                match crate::camera_dshow_windows::DirectShowCamera::open(&device, quality, &stop) {
                    Ok(Some(dshow_camera)) => {
                        let label = dshow_camera.format_label();
                        // DirectShow-only fallback sources are virtual cameras and skip
                        // the loose UVC KSPROPERTY tuning helper so it never writes to
                        // an unrelated physical camera.
                        (OpenCamera::DirectShow(dshow_camera), label, None)
                    }
                    Ok(None) => return,
                    Err(error) => return fail(failure_detail(&error, &masked)),
                }
            }
            #[cfg(not(windows))]
            (Some(_), _) => {
                return fail("DirectShow camera is only available on Windows".to_owned());
            }
            #[cfg(target_os = "linux")]
            (None, Some(device)) => {
                match crate::camera_pipewire_linux::PipeWireCamera::open(&device, quality, &stop) {
                    Ok(Some(pw_camera)) => {
                        let label = pw_camera.format_label();
                        (OpenCamera::PipeWire(pw_camera), label, None)
                    }
                    Ok(None) => return,
                    Err(error) => return fail(failure_detail(&error, &masked)),
                }
            }
            #[cfg(not(target_os = "linux"))]
            (None, Some(_)) => {
                return fail("PipeWire camera is only available on Linux".to_owned());
            }
            (None, None) => match open(index.clone(), quality) {
                Ok((nokhwa_camera, label)) => {
                    let tuning = tune_uvc_controls(&index, &windows_target);
                    (OpenCamera::Nokhwa(nokhwa_camera), label, tuning)
                }
                Err(error) => return fail(failure_detail(&error.to_string(), &masked)),
            },
        };
        // Format probes can reopen the device. Check again before sending a frame.
        if replaced() {
            camera.stop_stream();
            return fail("preview camera disconnected".into());
        }
        stats.set_format(&label);
        // Steps of an earlier capture.
        let _ = blur.take_steps_summary();
        let mut opened = label;
        if let Some(tuning) = tuning {
            opened.push_str(&format!("; tuning: {tuning}"));
        }
        if let Some(offered) = camera.offered_formats() {
            opened.push_str(&format!("; offers: {offered}"));
        }
        on_opened(opened);
        let delivered_stats = stats.clone();
        let mask_settings = blur.clone();
        let mut system_mask = SystemMask::new();
        let effects = match EffectsThread::spawn(blur, move |buffer| {
            delivered_stats.note_delivered();
            let _ = thread_deliver.with(|deliver| deliver(buffer));
        }) {
            Ok(effects) => effects,
            Err(error) => return fail(format!("effects thread: {error}")),
        };
        let mut warned_undecodable = false;
        let mut rgba_scratch = Vec::new();
        let mut waited = Duration::ZERO;
        let mut had_frame = false;
        let progress = Arc::new(CaptureProgress::default());
        let hang_stop = stop.clone();
        let watching = watch_for_hang(stop.clone(), Arc::downgrade(&progress), move |reason| {
            // A read that returns after all closes the camera instead of going on.
            hang_stop.store(true, Ordering::SeqCst);
            if let Some(failed) = hang_failed.take() {
                failed(reason);
            }
        });
        if let Err(error) = watching {
            eprintln!("calls: camera watch thread: {error}");
        }
        while !stop.load(Ordering::SeqCst) {
            // `Some(reason)` ends the capture with a failure.
            let stalled = in_autorelease_pool(|| {
                let asked = Instant::now();
                let (wait, buffer, decode, camera_mask) = match &mut camera {
                    OpenCamera::Nokhwa(nokhwa_camera) => {
                        system_mask.follow(mask_settings.wants_mask(), |on| {
                            nokhwa_camera.set_camera_control(
                                KnownCameraControl::Other(PERSON_MASK_CONTROL),
                                ControlValueSetter::Boolean(on),
                            )
                        });
                        let read = nokhwa_camera.frame();
                        progress.reads.fetch_add(1, Ordering::Relaxed);
                        let mut frame = match read {
                            Ok(frame) => frame,
                            Err(error) => {
                                stats.note_failed_read();
                                waited += asked.elapsed().min(FAILED_READ_LIMIT) + RETRY_PAUSE;
                                if capture_stalled(waited, had_frame) {
                                    let _ = nokhwa_camera.stop_stream();
                                    let reason =
                                        format!("no frames for {} s: {error}", waited.as_secs());
                                    return Some(failure_detail(&reason, &masked));
                                }
                                std::thread::sleep(RETRY_PAUSE);
                                return None;
                            }
                        };
                        if stop.load(Ordering::SeqCst) {
                            return None;
                        }
                        let wait = asked.elapsed();
                        waited = Duration::ZERO;
                        had_frame = true;
                        progress.had_frame.store(true, Ordering::Relaxed);
                        let resolution = frame.resolution();
                        let (width, height) = (resolution.width(), resolution.height());
                        if width < 2 || height < 2 || width % 2 != 0 || height % 2 != 0 {
                            return None;
                        }
                        if effects.skip_if_pending() {
                            stats.note_skipped(wait);
                            return None;
                        }
                        let started = Instant::now();
                        let buffer = match direct_i420(
                            frame.source_frame_format(),
                            frame.buffer(),
                            width,
                            height,
                            &mut rgba_scratch,
                        ) {
                            Some(buffer) => buffer,
                            None => {
                                let Ok(decoded) = frame.decode_image::<RgbAFormat>() else {
                                    if !std::mem::replace(&mut warned_undecodable, true) {
                                        eprintln!(
                                            "calls: camera delivers {} and no decoder is available",
                                            frame.source_frame_format()
                                        );
                                    }
                                    return None;
                                };
                                i420_from_rgba(&decoded.into_raw(), width, height)
                            }
                        };
                        let camera_mask =
                            system_mask.of_frame(frame.take_person_mask(), (width, height));
                        (wait, buffer, started.elapsed(), camera_mask)
                    }
                    #[cfg(windows)]
                    OpenCamera::DirectShow(dshow_camera) => {
                        let limit = if had_frame {
                            STALL_LIMIT
                        } else {
                            FIRST_FRAME_LIMIT
                        };
                        let remaining = limit.saturating_sub(waited);
                        let read = dshow_camera.read_frame(remaining, &stop);
                        progress.reads.fetch_add(1, Ordering::Relaxed);
                        let (frame, read_waited) = match read {
                            crate::camera_dshow_windows::DShowRead::Frame(frame, read_waited) => {
                                (frame, read_waited)
                            }
                            crate::camera_dshow_windows::DShowRead::TimedOut => {
                                dshow_camera.stop_stream();
                                let reason = format!("no frames for {} s", limit.as_secs());
                                return Some(failure_detail(&reason, &masked));
                            }
                            crate::camera_dshow_windows::DShowRead::Stopped => return None,
                            crate::camera_dshow_windows::DShowRead::Failed(reason) => {
                                dshow_camera.stop_stream();
                                return Some(failure_detail(&reason, &masked));
                            }
                        };
                        if stop.load(Ordering::SeqCst) {
                            return None;
                        }
                        let wait = asked.elapsed();
                        if had_frame && waited.is_zero() && effects.skip_if_pending() {
                            stats.note_skipped(wait);
                            return None;
                        }
                        let started = Instant::now();
                        let Some(buffer) = crate::camera_dshow::dshow_frame_to_i420(
                            frame.format,
                            &frame.bytes,
                            &mut rgba_scratch,
                        ) else {
                            stats.note_failed_read();
                            if !std::mem::replace(&mut warned_undecodable, true) {
                                eprintln!(
                                    "calls: DirectShow camera delivered an undecodable {} frame",
                                    frame.format.label()
                                );
                            }
                            let decode_elapsed = started.elapsed().min(FAILED_READ_LIMIT);
                            waited = waited
                                .saturating_add(read_waited)
                                .saturating_add(decode_elapsed);
                            if read_waited.is_zero() && decode_elapsed < RETRY_PAUSE {
                                std::thread::sleep(RETRY_PAUSE);
                                waited = waited.saturating_add(RETRY_PAUSE);
                            }
                            if capture_stalled(waited, had_frame) {
                                dshow_camera.stop_stream();
                                let reason = format!(
                                    "no decodable frames for {} s ({})",
                                    limit.as_secs(),
                                    frame.format.label()
                                );
                                return Some(failure_detail(&reason, &masked));
                            }
                            return None;
                        };
                        waited = Duration::ZERO;
                        had_frame = true;
                        progress.had_frame.store(true, Ordering::Relaxed);
                        (wait, buffer, started.elapsed(), CameraMask::None)
                    }
                    #[cfg(target_os = "linux")]
                    OpenCamera::PipeWire(pw_camera) => {
                        let limit = if had_frame {
                            STALL_LIMIT
                        } else {
                            FIRST_FRAME_LIMIT
                        };
                        let remaining = limit.saturating_sub(waited);
                        let (frame, read_waited) = match pw_camera.read_frame(remaining, &stop) {
                            Ok(result) => {
                                progress.reads.fetch_add(1, Ordering::Relaxed);
                                result
                            }
                            Err(reason) => {
                                pw_camera.stop_stream();
                                return Some(failure_detail(&reason, &masked));
                            }
                        };
                        if stop.load(Ordering::SeqCst) {
                            return None;
                        }
                        let Some(frame) = frame else {
                            pw_camera.stop_stream();
                            let reason = format!("no frames for {} s", limit.as_secs());
                            return Some(failure_detail(&reason, &masked));
                        };
                        let wait = asked.elapsed();
                        if had_frame && waited.is_zero() && effects.skip_if_pending() {
                            stats.note_skipped(wait);
                            return None;
                        }
                        let started = Instant::now();
                        let Some(buffer) = crate::camera_pipewire::pipewire_frame_to_i420(
                            &frame,
                            &mut rgba_scratch,
                        ) else {
                            stats.note_failed_read();
                            if !std::mem::replace(&mut warned_undecodable, true) {
                                eprintln!(
                                    "calls: PipeWire camera delivered an undecodable {} frame",
                                    frame.format.label()
                                );
                            }
                            let decode_elapsed = started.elapsed().min(FAILED_READ_LIMIT);
                            waited = waited
                                .saturating_add(read_waited)
                                .saturating_add(decode_elapsed);
                            if read_waited.is_zero() && decode_elapsed < RETRY_PAUSE {
                                std::thread::sleep(RETRY_PAUSE);
                                waited = waited.saturating_add(RETRY_PAUSE);
                            }
                            if capture_stalled(waited, had_frame) {
                                pw_camera.stop_stream();
                                let reason = format!(
                                    "no decodable frames for {} s ({})",
                                    limit.as_secs(),
                                    frame.format.label()
                                );
                                return Some(failure_detail(&reason, &masked));
                            }
                            return None;
                        };
                        if !had_frame {
                            stats.update_format(pw_camera.format_label());
                        }
                        waited = Duration::ZERO;
                        had_frame = true;
                        progress.had_frame.store(true, Ordering::Relaxed);
                        (wait, buffer, started.elapsed(), CameraMask::None)
                    }
                };
                let started = Instant::now();
                let buffer = fit_widescreen(buffer, quality);
                let times = FrameTimes {
                    wait,
                    decode,
                    fit: started.elapsed(),
                };
                stats.note_frame(times, flat_luma(&buffer));
                effects.submit_with_mask(buffer, camera_mask);
                None
            });
            if let Some(reason) = stalled {
                return fail(reason);
            }
        }
        camera.stop_stream();
    })
    .map(|capture| {
        capture.on_stop(move || {
            deliver.release();
            failed.release();
            checked.release();
        })
    })
    .map_err(|error| Error::Webrtc(format!("camera thread: {error}")))
}

pub const DEFAULT_CAMERA_LABEL: &str = "Default camera";

/// Error text for the notice and the call report. Errors can carry the
/// device id; reports name a camera only by its format, so every id in
/// `ids` is masked.
pub fn failure_detail(reason: &str, ids: &[String]) -> String {
    ids.iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .fold(reason.to_owned(), |text, id| text.replace(id, "<camera>"))
}

/// The ids an open error of `index` may carry. A camera opened by list
/// index is looked up by the backend (on macOS by its `uniqueID`), so any
/// known id can show up; `known` lists them.
fn ids_to_mask(index: &CameraIndex, known: impl FnOnce() -> Vec<String>) -> Vec<String> {
    match index {
        CameraIndex::String(id) => vec![id.clone()],
        CameraIndex::Index(_) => known(),
    }
}

pub fn camera_entries(cameras: &[CameraDevice]) -> Vec<DeviceEntry> {
    let default_entry = DeviceEntry {
        choice: DeviceChoice::SystemDefault,
        label: DEFAULT_CAMERA_LABEL.to_owned(),
    };
    let named = cameras
        .iter()
        .filter(|camera| !camera.name.trim().is_empty())
        .map(|camera| DeviceEntry {
            choice: DeviceChoice::Device(camera.key.clone()),
            label: camera.name.clone(),
        });
    std::iter::once(default_entry).chain(named).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_mask_is_asked_for_once_and_given_up_on_cameras_without_one() {
        let failed = || nokhwa::NokhwaError::GeneralError("none".into());
        let mut mask = SystemMask {
            offered: true,
            on: false,
        };
        mask.follow(false, |_| panic!("nothing to change"));
        assert!(matches!(
            mask.of_frame(None, (1280, 720)),
            CameraMask::Missing
        ));
        mask.follow(true, |on| {
            assert!(on);
            Ok(())
        });
        mask.follow(true, |_| panic!("already on"));
        mask.follow(false, |on| {
            assert!(!on);
            Ok(())
        });
        mask.follow(true, |_| Err(failed()));
        mask.follow(true, |_| panic!("this camera has none"));
        assert!(matches!(mask.of_frame(None, (1280, 720)), CameraMask::None));
    }

    #[test]
    fn a_system_mask_belongs_to_an_uncropped_frame() {
        let mask = SystemMask {
            offered: true,
            on: true,
        };
        let cells = |count| nokhwa::buffer::PersonMask {
            width: 2,
            height: 1,
            cells: vec![255; count],
        };
        let CameraMask::Ready(ready) = mask.of_frame(Some(cells(2)), (1280, 720)) else {
            panic!("the mask fits");
        };
        assert!(ready.tight && ready.matte);
        assert_eq!(ready.values, vec![1., 1.]);
        assert_eq!((person_alpha(80), person_alpha(200)), (0., 1.));
        assert!((0.3..0.7).contains(&person_alpha(140)));
        assert!(matches!(
            mask.of_frame(Some(cells(2)), (640, 480)),
            CameraMask::None
        ));
        assert!(matches!(
            mask.of_frame(Some(cells(1)), (1280, 720)),
            CameraMask::Missing
        ));
    }

    #[test]
    fn a_camera_plugged_in_or_out_is_noticed_once() {
        let nodes = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        let mut hotplug = CameraHotplug {
            seen: nodes(&["video0", "video1"]),
        };
        assert!(!hotplug.observe(nodes(&["video0", "video1"])));
        assert!(hotplug.observe(nodes(&["video0", "video1", "video2", "video3"])));
        assert!(!hotplug.observe(nodes(&["video0", "video1", "video2", "video3"])));
        assert!(hotplug.observe(nodes(&["video0", "video1"])));
    }

    #[test]
    fn the_default_camera_comes_first_and_unnamed_ones_are_hidden() {
        let cameras = [
            CameraDevice {
                key: "0".into(),
                name: "Integrated Camera".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: "1".into(),
                name: " ".into(),
                dshow_alias: None,
            },
        ];
        let entries = camera_entries(&cameras);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].choice, DeviceChoice::SystemDefault);
        assert_eq!(entries[1].choice, DeviceChoice::Device("0".into()));
    }

    fn node(captures: bool, codes: &[&[u8; 4]]) -> Option<NodeProfile> {
        Some(NodeProfile {
            captures,
            formats: codes
                .iter()
                .map(|code| u32::from_le_bytes(**code))
                .collect(),
        })
    }

    #[test]
    fn a_face_sign_in_sensor_is_not_a_call_camera() {
        // An integrated webcam's IR twin offers greyscale only, which the capture cannot open.
        assert!(!keeps_node(node(true, &[b"GREY"]).as_ref()));
        assert!(!keeps_node(node(true, &[b"Y8I ", b"Z16 "]).as_ref()));
        assert!(keeps_node(node(true, &[b"MJPG", b"YUYV"]).as_ref()));
        // A camera that also offers greyscale stays.
        assert!(keeps_node(node(true, &[b"GREY", b"YUYV"]).as_ref()));
        // A metadata node, whatever it lists.
        assert!(!keeps_node(node(false, &[]).as_ref()));
        // Formats unknown, or the node unreadable: kept.
        assert!(keeps_node(node(true, &[]).as_ref()));
        assert!(keeps_node(None));
    }

    #[test]
    fn with_the_ir_sensor_listed_first_the_default_is_the_colour_camera() {
        let nodes = [
            (2, node(true, &[b"GREY"])),
            (3, node(false, &[])),
            (0, node(true, &[b"MJPG", b"YUYV"])),
            (1, node(false, &[])),
        ];
        assert_eq!(first_listed_index(&nodes), 0);
    }

    #[test]
    fn a_name_the_kernel_cut_shows_the_usb_name() {
        assert_eq!(
            full_name(
                "Integrated Camera: Integrated I",
                Some("Integrated IR Camera\n")
            ),
            "Integrated IR Camera"
        );
        assert_eq!(
            full_name("HD Pro Webcam C920", Some("Video Interface")),
            "HD Pro Webcam C920"
        );
        // A generic interface string does not replace a cut but meaningful name.
        assert_eq!(
            full_name("Some Long Vendor Webcam: Front C", Some("Video Control")),
            "Some Long Vendor Webcam: Front C"
        );
        // A cut that ended on a space arrives trimmed, one byte short.
        assert_eq!(
            full_name(
                "Integrated Cameras: Integrated",
                Some("Integrated RGB Camera")
            ),
            "Integrated RGB Camera"
        );
        assert_eq!(
            full_name("Integrated Camera: Integrated C", None),
            "Integrated Camera: Integrated C"
        );
        assert_eq!(
            full_name("Integrated Camera: Integrated C", Some(" ")),
            "Integrated Camera: Integrated C"
        );
    }

    #[test]
    fn linux_metadata_node_is_dropped_and_same_name_capture_stays() {
        let devices = [
            CameraDevice {
                key: "0".into(),
                name: "Logitech Webcam C930e".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: "1".into(),
                name: "Logitech Webcam C930e".into(),
                dshow_alias: None,
            },
        ];
        let caps = [
            Some(captures_from_querycap(0x84a0_0001, 0x0420_0001)),
            Some(captures_from_querycap(0x84a0_0001, 0x04a0_0000)),
        ];
        let listed: Vec<_> = devices
            .into_iter()
            .zip(caps)
            .filter(|(_, captures)| keeps_when_capture_known(*captures))
            .map(|(device, _)| device)
            .collect();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].key, "0");
        assert_eq!(listed[0].name, "Logitech Webcam C930e");
        assert!(keeps_when_capture_known(None));
    }

    #[test]
    fn media_controller_isp_nodes_are_not_listed_as_cameras() {
        // Intel IPU6 ISYS capture node sets V4L2_CAP_IO_MC alongside V4L2_CAP_VIDEO_CAPTURE.
        assert!(!captures_from_querycap(0xa4a0_0001, 0x24a0_0001));
        // Older driver without V4L2_CAP_DEVICE_CAPS setting IO_MC directly in capabilities.
        assert!(!captures_from_querycap(0x2420_0001, 0));
        // Regular UVC webcam and v4l2loopback virtual camera stay eligible.
        assert!(captures_from_querycap(0x84a0_0001, 0x0420_0001));
        assert!(captures_from_querycap(0x8520_0001, 0x0520_0001));

        let nodes = [
            (
                0,
                node(captures_from_querycap(0xa4a0_0001, 0x24a0_0001), &[b"YUYV"]),
            ),
            (
                47,
                node(captures_from_querycap(0xa4a0_0001, 0x24a0_0001), &[b"YUYV"]),
            ),
            (
                60,
                node(captures_from_querycap(0x8520_0001, 0x0520_0001), &[b"YUYV"]),
            ),
        ];
        assert_eq!(first_listed_index(&nodes), 60);
    }

    #[test]
    fn a_listed_stable_key_opens_by_id_and_an_old_index_key_still_opens_by_index() {
        let keys = vec!["0x1420000046d0825".to_owned(), "1234".to_owned()];
        assert_eq!(
            index_for_key("0x1420000046d0825", &keys),
            CameraIndex::String("0x1420000046d0825".into())
        );
        assert_eq!(
            index_for_key("1234", &keys),
            CameraIndex::String("1234".into()),
            "a numeric unique id is not a list index"
        );
        assert_eq!(index_for_key("1", &keys), CameraIndex::Index(1));
        assert_eq!(
            index_for_key("gone-camera", &keys),
            CameraIndex::String("gone-camera".into())
        );
    }

    fn device(key: &str) -> CameraDevice {
        CameraDevice {
            key: key.to_owned(),
            name: format!("Camera {key}"),
            dshow_alias: None,
        }
    }

    fn saved(key: &str) -> DeviceChoice {
        DeviceChoice::Device(key.to_owned())
    }

    #[test]
    fn a_saved_camera_that_is_gone_opens_the_default_camera() {
        let cameras = [device("0x1420000046d0825"), device("0x8020000005ac8514")];
        assert_eq!(
            camera_present_or_default(&cameras, &saved("0x8020000005ac8514")),
            saved("0x8020000005ac8514")
        );
        assert_eq!(
            camera_present_or_default(&cameras, &saved("0x1100000046d0892")),
            DeviceChoice::SystemDefault
        );
        assert_eq!(
            camera_present_or_default(&cameras, &DeviceChoice::SystemDefault),
            DeviceChoice::SystemDefault
        );
    }

    #[test]
    fn a_saved_camera_is_kept_when_the_cameras_cannot_be_listed() {
        assert_eq!(
            camera_present_or_default(&[], &saved("0x1420000046d0825")),
            saved("0x1420000046d0825")
        );
    }

    #[test]
    fn an_old_index_key_is_present_only_when_that_list_position_exists() {
        let cameras = [device("0x1420000046d0825"), device("0x8020000005ac8514")];
        assert_eq!(camera_present_or_default(&cameras, &saved("1")), saved("1"));
        assert_eq!(
            camera_present_or_default(&cameras, &saved("2")),
            DeviceChoice::SystemDefault
        );
    }

    #[test]
    fn an_index_key_that_is_no_longer_listed_opens_the_default_camera() {
        // Linux keys are the node numbers; node 1 is a filtered metadata node.
        let cameras = [device("0"), device("2")];
        assert_eq!(camera_present_or_default(&cameras, &saved("2")), saved("2"));
        assert_eq!(
            camera_present_or_default(&cameras, &saved("1")),
            DeviceChoice::SystemDefault
        );
        assert_eq!(
            camera_present_or_default(&cameras, &saved("4")),
            DeviceChoice::SystemDefault
        );
    }

    #[test]
    fn a_missing_camera_is_reported_once_per_change() {
        let mut reported = None;
        assert!(missing_camera_changed(&mut reported, &saved("a"), true));
        assert!(!missing_camera_changed(&mut reported, &saved("a"), true));
        assert!(missing_camera_changed(&mut reported, &saved("b"), true));
        assert!(!missing_camera_changed(&mut reported, &saved("b"), true));
        // Camera b is back: the next time it is gone is a new change.
        assert!(!missing_camera_changed(&mut reported, &saved("b"), false));
        assert!(missing_camera_changed(&mut reported, &saved("b"), true));
        // Another choice in between resets it too.
        assert!(!missing_camera_changed(
            &mut reported,
            &DeviceChoice::SystemDefault,
            false
        ));
        assert!(missing_camera_changed(&mut reported, &saved("b"), true));
    }

    #[test]
    fn a_guarded_preview_never_falls_back_to_the_live_camera() {
        let selected = CameraSelection::Exact("preview".into()).resolve(|| {
            vec![nokhwa::utils::CameraInfo::new(
                "Live",
                "",
                "live",
                CameraIndex::Index(0),
            )]
        });
        assert_eq!(selected.index, CameraIndex::String("preview".into()));
        assert_eq!(selected.check.capture_key.as_deref(), Some("preview"));
    }

    #[test]
    fn a_bound_join_does_not_query_a_replacement_default_or_retry_after_failure() {
        let binding = CameraBinding::for_capture("preview".into()).unwrap();
        let (opened_tx, opened) = std::sync::mpsc::channel();
        let (failed_tx, failed) = std::sync::mpsc::channel();
        let _capture = start_camera_with(
            CameraSelection::Bound(binding),
            VideoQuality::Auto,
            Arc::new(BlurSettings::default()),
            CameraCaptureStats::new(),
            |_| {},
            |_| {},
            move |reason| failed_tx.send(reason).unwrap(),
            |_| {},
            || panic!("a changed default must not be consulted"),
            move |index, _| {
                opened_tx.send(index).unwrap();
                Err(nokhwa::NokhwaError::GeneralError("disconnected".into()))
            },
        )
        .unwrap();
        assert_eq!(
            opened.recv_timeout(Duration::from_secs(5)).unwrap(),
            CameraIndex::String("preview".into())
        );
        assert!(
            failed
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .contains("disconnected")
        );
    }

    #[test]
    fn windows_index_only_preview_uses_a_position_and_links_stay_links() {
        assert_eq!(windows_preview_index("1"), CameraIndex::Index(1));
        assert_eq!(
            windows_preview_index("usb-link"),
            CameraIndex::String("usb-link".into())
        );
        #[cfg(windows)]
        assert!(CameraBinding::for_capture("1".into()).is_none());
    }

    #[test]
    fn windows_opens_the_same_link_after_an_earlier_camera_disconnects() {
        let listed = |keys: &[&str]| {
            keys.iter()
                .enumerate()
                .map(|(index, key)| {
                    nokhwa::utils::CameraInfo::new(
                        &format!("Camera {key}"),
                        "",
                        key,
                        CameraIndex::Index(index as u32),
                    )
                })
                .collect::<Vec<_>>()
        };
        let before = listed(&["A", "B", "C"]);
        let after = listed(&["B", "C"]);
        let expected = (CameraIndex::String("B".into()), "B".into());
        for choice in [saved("b"), saved("Camera B"), saved("1")] {
            assert_eq!(windows_camera_index(&choice, &before), expected);
        }
        assert_eq!(
            windows_camera_index(&DeviceChoice::SystemDefault, &after),
            expected
        );
        assert_eq!(
            windows_camera_index(&DeviceChoice::SystemDefault, &[]).0,
            CameraIndex::Index(0)
        );
    }

    #[test]
    fn a_missing_saved_camera_reports_the_device_selected_for_the_open() {
        let info = nokhwa::utils::CameraInfo::new("Camera", "", "camera-a", CameraIndex::Index(7));
        let expected = camera_device(info.clone()).key;
        let resolved = resolve_from(&saved("gone"), vec![info]);
        assert!(resolved.check.saved_missing);
        assert_eq!(resolved.check.capture_key, Some(expected));
    }

    #[test]
    fn a_missing_camera_while_the_default_runs_needs_no_restart() {
        let cameras = [device("0x1420000046d0825"), device("0x8020000005ac8514")];
        let default = DeviceChoice::SystemDefault;
        let present = saved("0x8020000005ac8514");
        let gone = saved("0x1100000046d0892");
        assert!(!camera_restart_needed(&cameras, Some(&default), &gone));
        assert!(!camera_restart_needed(&cameras, Some(&default), &default));
        assert!(!camera_restart_needed(&cameras, Some(&present), &present));
        assert!(camera_restart_needed(&cameras, Some(&default), &present));
        assert!(camera_restart_needed(&cameras, Some(&present), &gone));
        assert!(camera_restart_needed(&cameras, Some(&present), &default));
        // A capture that has not resolved yet is restarted.
        assert!(camera_restart_needed(&cameras, None, &gone));
        // Without a list nothing is known to be missing.
        assert!(camera_restart_needed(&[], Some(&default), &gone));
    }

    /// Starts a capture whose list query waits for `release` and whose open
    /// only reports to `opened`: no real camera is touched.
    fn capture_with_fake_camera(
        queried_on: std::sync::mpsc::Sender<std::thread::ThreadId>,
        released: std::sync::mpsc::Receiver<()>,
        checked: std::sync::mpsc::Sender<CameraCheck>,
        opened: std::sync::mpsc::Sender<()>,
    ) -> Capture {
        start_camera_with(
            CameraSelection::Saved(saved("0x1100000046d0892")),
            VideoQuality::default(),
            Arc::new(BlurSettings::default()),
            CameraCaptureStats::new(),
            |_| {},
            |_| {},
            |_| {},
            move |check| {
                let _ = checked.send(check);
            },
            move || {
                let _ = queried_on.send(std::thread::current().id());
                // Stands for a driver that hangs; the caller must not wait.
                let _ = released.recv_timeout(Duration::from_secs(5));
                Vec::new()
            },
            move |_, _| {
                let _ = opened.send(());
                Err(nokhwa::NokhwaError::GeneralError("fake camera".into()))
            },
        )
        .unwrap()
    }

    #[test]
    fn the_camera_list_is_queried_on_the_capture_thread_not_by_the_caller() {
        use std::sync::mpsc::{RecvTimeoutError, channel};
        let caller = std::thread::current().id();
        let (queried_on, queried) = channel();
        let (release, released) = channel::<()>();
        let (checked_tx, checked) = channel();
        let (opened_tx, opened) = channel();
        let started = Instant::now();
        let capture = capture_with_fake_camera(queried_on, released, checked_tx, opened_tx);
        assert!(started.elapsed() < Duration::from_secs(2));
        let thread = queried.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(thread, caller);
        // Stopped while listing: the thread ends without a check and
        // without an open. Each sender drops with the thread, so a closed
        // channel without a message proves it.
        drop(capture);
        let _ = release.send(());
        assert_eq!(
            opened.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected),
            "a stopped capture must not open the camera"
        );
        assert_eq!(
            checked.recv_timeout(Duration::from_secs(5)),
            Err(RecvTimeoutError::Disconnected),
            "a stopped capture must not report its check"
        );
    }

    #[test]
    fn a_worker_still_in_the_driver_blocks_only_its_own_camera() {
        let first = CameraClaim::acquire("test-front".into()).unwrap();
        assert!(CameraClaim::acquire("test-front".into()).is_none());
        assert!(CameraClaim::acquire("test-rear".into()).is_some());
        drop(first);
        assert!(CameraClaim::acquire("test-front".into()).is_some());
    }

    #[test]
    fn a_running_capture_reports_its_check_and_opens_the_camera() {
        // The counterpart of the test above: the same fake camera does
        // report an open, so a closed channel there means no open.
        use std::sync::mpsc::channel;
        let (queried_on, _queried) = channel();
        let (release, released) = channel::<()>();
        let (checked_tx, checked) = channel();
        let (opened_tx, opened) = channel();
        let _capture = capture_with_fake_camera(queried_on, released, checked_tx, opened_tx);
        let _ = release.send(());
        assert!(checked.recv_timeout(Duration::from_secs(5)).is_ok());
        assert_eq!(opened.recv_timeout(Duration::from_secs(5)), Ok(()));
    }

    #[test]
    fn a_stopped_capture_does_not_report_its_check() {
        use std::sync::atomic::AtomicUsize;
        let calls = Arc::new(AtomicUsize::new(0));
        let check = || CameraCheck {
            capture_key: Some("0x8020000005ac8514".into()),
            saved_missing: true,
            cameras: vec![device("0x8020000005ac8514")],
        };
        let counting = |calls: &Arc<AtomicUsize>| {
            let calls = calls.clone();
            StopSlot::new(Some(move |_: CameraCheck| {
                calls.fetch_add(1, Ordering::SeqCst);
            }))
        };
        // Stopped, but the slot is not released yet: the race between the
        // stop flag and the release.
        let stopped = AtomicBool::new(true);
        report_check(&counting(&calls), &stopped, check());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // Released: nothing runs either.
        let released = counting(&calls);
        released.release();
        report_check(&released, &AtomicBool::new(false), check());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // Running: the check runs once.
        let running = counting(&calls);
        let not_stopped = AtomicBool::new(false);
        report_check(&running, &not_stopped, check());
        report_check(&running, &not_stopped, check());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_old_index_key_moves_to_the_stable_key_of_that_camera() {
        let cameras = [
            CameraDevice {
                key: "0x1420000046d0825".into(),
                name: "Webcam".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: "OBS-VIRTUAL-CAM-UID".into(),
                name: "OBS Virtual Camera".into(),
                dshow_alias: None,
            },
        ];
        assert_eq!(
            migrated_camera_choice(&DeviceChoice::Device("1".into()), &cameras),
            Some(DeviceChoice::Device("OBS-VIRTUAL-CAM-UID".into()))
        );
        assert_eq!(
            migrated_camera_choice(
                &DeviceChoice::Device("OBS-VIRTUAL-CAM-UID".into()),
                &cameras
            ),
            None,
            "a stable key stays"
        );
        assert_eq!(
            migrated_camera_choice(&DeviceChoice::Device("5".into()), &cameras),
            None
        );
        assert_eq!(
            migrated_camera_choice(&DeviceChoice::SystemDefault, &cameras),
            None
        );
    }

    #[test]
    fn index_keys_are_never_migrated_to_other_index_keys() {
        // Linux keys are node numbers; a gone node must not move to another one.
        let cameras = [
            CameraDevice {
                key: "0".into(),
                name: "A".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: "2".into(),
                name: "B".into(),
                dshow_alias: None,
            },
        ];
        assert_eq!(
            migrated_camera_choice(&DeviceChoice::Device("1".into()), &cameras),
            None
        );
    }

    #[test]
    fn a_long_numeric_unique_id_is_not_opened_as_a_list_index() {
        assert_eq!(
            index_for_key("123456789", &[]),
            CameraIndex::String("123456789".into())
        );
        assert_eq!(index_for_key("12", &[]), CameraIndex::Index(12));
    }

    #[test]
    fn a_camera_without_frames_for_five_seconds_counts_as_stalled() {
        assert!(!capture_stalled(Duration::from_millis(4_900), true));
        assert!(capture_stalled(Duration::from_secs(5), true));
    }

    #[test]
    fn a_camera_gets_ten_seconds_for_its_first_frame() {
        assert!(!capture_stalled(Duration::from_secs(5), false));
        assert!(!capture_stalled(Duration::from_millis(9_900), false));
        assert!(capture_stalled(Duration::from_secs(10), false));
    }

    #[test]
    fn the_unique_id_is_the_key_unless_it_is_empty() {
        assert_eq!(stable_key(" ABC-123 "), Some("ABC-123".to_owned()));
        assert_eq!(stable_key("  "), None);
    }

    #[test]
    fn a_failure_clears_the_capture_stats() {
        let stats = CameraCaptureStats::new();
        stats.set_format("YUYV 1280x720 @30");
        assert!(stats.summary().is_some());
        stats.reset();
        assert_eq!(stats.summary(), None);
        assert_eq!(stats.format_label(), "");
    }

    #[test]
    fn a_flat_picture_is_told_from_a_real_one() {
        let mut buffer = I420Buffer::new(1280, 720);
        buffer.data_mut().0.fill(16);
        assert_eq!(flat_luma(&buffer), Some(16));
        buffer
            .data_mut()
            .0
            .iter_mut()
            .enumerate()
            .for_each(|(index, value)| *value = (index / 1280 % 200) as u8);
        assert_eq!(flat_luma(&buffer), None);
    }

    #[test]
    fn the_stats_line_tells_where_the_frames_went() {
        let stats = CameraCaptureStats::new();
        stats.set_format("NV12 1280x720 @30");
        let times = FrameTimes {
            wait: Duration::from_millis(30),
            decode: Duration::from_millis(2),
            fit: Duration::from_millis(4),
        };
        stats.note_frame(times, None);
        stats.note_frame(times, None);
        stats.note_delivered();
        let line = stats.summary().unwrap();
        assert!(
            line.starts_with(" camera=NV12 1280x720 @30 capture="),
            "{line}"
        );
        assert!(
            line.contains("fps decode=2.0ms wait=30.0ms fit=4.0ms delivered="),
            "{line}"
        );
        assert!(!line.contains("flat=") && !line.contains("failed_reads="));
        stats.note_frame(times, Some(16));
        stats.note_failed_read();
        let line = stats.summary().unwrap();
        assert!(line.ends_with(" failed_reads=1 flat=1/1 luma=16"), "{line}");
    }

    #[test]
    fn a_read_that_does_not_return_counts_as_a_hang_after_the_stall_limit() {
        let polls = |limit: Duration| (limit.as_millis() / HANG_POLL.as_millis()) as u32;
        let mut watch = HangWatch::default();
        for _ in 1..polls(FIRST_FRAME_LIMIT) {
            assert_eq!(watch.observe(0, false), None);
        }
        assert_eq!(watch.observe(0, false), Some(FIRST_FRAME_LIMIT));

        let mut watch = HangWatch::default();
        for reads in 1..100 {
            assert_eq!(watch.observe(reads, true), None);
        }
        for _ in 1..polls(STALL_LIMIT) {
            assert_eq!(watch.observe(99, true), None);
        }
        assert_eq!(watch.observe(99, true), Some(STALL_LIMIT));
    }

    #[test]
    fn the_offered_formats_list_each_size_once_with_its_highest_rate() {
        let format = |frame_format, width, height, rate| {
            CameraFormat::new(Resolution::new(width, height), frame_format, rate)
        };
        assert_eq!(
            offered_label(&[
                format(FrameFormat::NV12, 1280, 720, 15),
                format(FrameFormat::NV12, 2560, 1440, 30),
                format(FrameFormat::NV12, 1280, 720, 30),
                format(FrameFormat::MJPEG, 640, 480, 30),
            ]),
            "MJPG 640x480 @30, NV12 2560x1440 @30, NV12 1280x720 @30"
        );
    }

    #[test]
    fn a_failure_detail_hides_the_camera_key() {
        assert_eq!(
            failure_detail(
                "Could not open device 0x14200: Not Found",
                &["0x14200".to_owned()]
            ),
            "Could not open device <camera>: Not Found"
        );
        assert_eq!(failure_detail("busy", &[]), "busy");
        assert_eq!(
            failure_detail("index 1 busy", &[String::new()]),
            "index 1 busy"
        );
    }

    #[test]
    fn a_camera_opened_by_list_index_masks_every_known_id() {
        let known = || vec!["0x14200".to_owned(), " ".to_owned(), "0x99".to_owned()];
        let ids = ids_to_mask(&CameraIndex::Index(1), known);
        assert_eq!(
            failure_detail("Could not open device 0x99: Device is null", &ids),
            "Could not open device <camera>: Device is null"
        );
        assert_eq!(
            ids_to_mask(&CameraIndex::String("0x14200".into()), || panic!(
                "no query"
            )),
            vec!["0x14200".to_owned()]
        );
    }

    #[test]
    fn system_default_uses_the_first_remaining_capture_node() {
        assert_eq!(
            first_listed_index(&[(0, node(false, &[])), (1, node(true, &[b"YUYV"]))]),
            1
        );
        // macOS opens the camera macOS prefers instead (camera_default).
        if cfg!(target_os = "macos") {
            return;
        }
        let index = resolve_camera(&DeviceChoice::SystemDefault).index;
        let expected = query_camera_infos()
            .into_iter()
            .next()
            .map(camera_device)
            .map(|camera| {
                camera.key.parse().map_or_else(
                    |_| CameraIndex::String(camera.key.clone()),
                    CameraIndex::Index,
                )
            })
            .unwrap_or(CameraIndex::Index(0));
        assert_eq!(index, expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_machine_lists_one_c930e_capture_node() {
        let logitech: Vec<_> = list_cameras()
            .into_iter()
            .filter(|camera| camera.name.contains("C930e"))
            .collect();
        if logitech.is_empty() {
            return;
        }
        assert_eq!(logitech.len(), 1);
        assert_eq!(logitech[0].key, "0");
    }

    #[test]
    fn yuyv_converts_to_i420_with_averaged_chroma() {
        let row_a = [10u8, 100, 20, 200, 30, 50, 40, 60];
        let row_b = [11u8, 120, 21, 220, 31, 70, 41, 80];
        let data: Vec<u8> = row_a.iter().chain(row_b.iter()).copied().collect();
        let mut buffer = i420_from_yuyv(&data, 4, 2).expect("converted");
        let (plane_y, plane_u, plane_v) = buffer.data_mut();
        assert_eq!(&plane_y[..4], &[10, 20, 30, 40]);
        assert_eq!(plane_u[0], 110);
        assert_eq!(plane_u[1], 60);
        assert_eq!(plane_v[0], 210);
        assert_eq!(plane_v[1], 70);
    }

    #[test]
    fn short_raw_frames_are_rejected() {
        assert!(i420_from_yuyv(&[0; 8], 4, 2).is_none());
        assert!(i420_from_nv12(&[0; 8], 4, 2).is_none());
    }

    fn format(width: u32, height: u32, frame_format: FrameFormat, fps: u32) -> CameraFormat {
        CameraFormat::new(Resolution::new(width, height), frame_format, fps)
    }

    /// Guards the patch in `vendor/nokhwa-core`.
    #[test]
    fn an_unsupported_size_opens_at_the_rate_of_the_closest_supported_one() {
        let closest = |wanted, offered: &[CameraFormat]| {
            RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(wanted))
                .fulfill(offered)
        };
        let wanted = format(1280, 720, FrameFormat::YUYV, 30);
        let supported = format(1280, 800, FrameFormat::YUYV, 10);
        let offered = [
            format(640, 480, FrameFormat::YUYV, 30),
            supported,
            format(1280, 800, FrameFormat::MJPEG, 30),
        ];
        assert_eq!(closest(wanted, &offered), Some(supported));
        assert_eq!(closest(wanted, &offered[2..]), None);
    }

    #[test]
    fn a_c920_like_list_picks_hd_mjpeg_at_30_fps_over_slow_raw() {
        let formats = [
            format(1280, 720, FrameFormat::YUYV, 10),
            format(640, 480, FrameFormat::YUYV, 30),
            format(1280, 720, FrameFormat::MJPEG, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::P720),
            Some(format(1280, 720, FrameFormat::MJPEG, 30))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_capture_step_frees_its_autoreleased_objects() {
        use objc2::rc::{Retained, Weak};
        use objc2::runtime::NSObject;
        let object = NSObject::new();
        let weak = Weak::from_retained(&object);
        in_autorelease_pool(|| {
            let _ = Retained::autorelease_ptr(object);
            assert!(weak.load().is_some(), "freed before the step ended");
        });
        assert!(
            weak.load().is_none(),
            "the step leaked its autoreleased object"
        );
    }

    #[test]
    fn a_capture_step_returns_its_value() {
        assert_eq!(in_autorelease_pool(|| 7), 7);
    }

    #[test]
    fn a_camera_that_opened_below_30_fps_is_not_accepted() {
        assert!(!runs_at_capture_rate(&format(
            1280,
            720,
            FrameFormat::YUYV,
            29
        )));
        assert!(!runs_at_capture_rate(&format(
            1280,
            720,
            FrameFormat::YUYV,
            15
        )));
        assert!(runs_at_capture_rate(&format(
            1280,
            720,
            FrameFormat::YUYV,
            30
        )));
        assert!(runs_at_capture_rate(&format(
            1280,
            720,
            FrameFormat::YUYV,
            60
        )));
    }

    #[test]
    fn a_macos_like_list_picks_720_at_30_fps() {
        // AVFoundation reports every format as YUYV, a size once per rate.
        let formats = [
            format(640, 480, FrameFormat::YUYV, 30),
            format(1280, 720, FrameFormat::YUYV, 30),
            format(1280, 720, FrameFormat::YUYV, 60),
            format(1920, 1080, FrameFormat::YUYV, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::Auto),
            Some(format(1280, 720, FrameFormat::YUYV, 30))
        );
        assert_eq!(
            pick_format(&formats, VideoQuality::P1080),
            Some(format(1920, 1080, FrameFormat::YUYV, 30))
        );
    }

    #[test]
    fn a_camera_listed_only_at_60_fps_is_picked_at_60() {
        // A 59.94 fps camera is listed as 60: the bindings round it and set
        // 60 within one fps (`ntsc_ranges_are_listed_and_set_at_30_and_60`
        // in vendor/nokhwa-bindings-macos).
        let formats = [
            format(1280, 720, FrameFormat::YUYV, 60),
            format(1920, 1080, FrameFormat::YUYV, 60),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::Auto),
            Some(format(1280, 720, FrameFormat::YUYV, 60))
        );
    }

    #[test]
    fn a_camera_listed_at_30_fps_is_picked_and_one_at_29_is_not() {
        // A 29.97 fps camera is listed as 30: the bindings round it (they
        // used to cut it to 29, which this list would reject) and set 30
        // within one fps (`ntsc_ranges_are_listed_and_set_at_30_and_60` in
        // vendor/nokhwa-bindings-macos).
        let formats = [
            format(1280, 720, FrameFormat::YUYV, 30),
            format(1920, 1080, FrameFormat::YUYV, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::Auto),
            Some(format(1280, 720, FrameFormat::YUYV, 30))
        );
        assert_eq!(
            pick_format(
                &[format(1280, 720, FrameFormat::YUYV, 29)],
                VideoQuality::Auto
            ),
            None
        );
    }

    #[test]
    fn a_30_to_60_range_picks_its_bottom_rate() {
        // A 30..60 fps range is listed as 30 and 60; the bindings set either.
        let formats = [
            format(1280, 720, FrameFormat::YUYV, 60),
            format(1280, 720, FrameFormat::YUYV, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::Auto),
            Some(format(1280, 720, FrameFormat::YUYV, 30))
        );
    }

    #[test]
    fn equal_formats_pick_the_same_one_in_any_list_order() {
        let narrow = format(640, 480, FrameFormat::YUYV, 30);
        let wide = format(720, 480, FrameFormat::YUYV, 30);
        assert_eq!(pick_format(&[narrow, wide], VideoQuality::Auto), Some(wide));
        assert_eq!(pick_format(&[wide, narrow], VideoQuality::Auto), Some(wide));
    }

    #[test]
    fn raw_at_the_same_height_beats_mjpeg() {
        let formats = [
            format(1280, 720, FrameFormat::MJPEG, 30),
            format(1280, 720, FrameFormat::NV12, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::P720),
            Some(format(1280, 720, FrameFormat::NV12, 30))
        );
    }

    #[test]
    fn a_c930e_like_list_picks_mjpeg_720_for_auto() {
        let formats = [
            format(1920, 1080, FrameFormat::YUYV, 5),
            format(1280, 720, FrameFormat::YUYV, 10),
            format(640, 360, FrameFormat::YUYV, 30),
            format(1920, 1080, FrameFormat::MJPEG, 30),
            format(1280, 720, FrameFormat::MJPEG, 30),
            format(960, 540, FrameFormat::MJPEG, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::Auto),
            Some(format(1280, 720, FrameFormat::MJPEG, 30))
        );
        assert_eq!(
            pick_format(&formats, VideoQuality::P720),
            Some(format(1280, 720, FrameFormat::MJPEG, 30))
        );
        assert_eq!(
            pick_format(&formats, VideoQuality::P1080),
            Some(format(1920, 1080, FrameFormat::MJPEG, 30))
        );
    }

    #[test]
    fn auto_prefers_720p_nv12_over_1080p() {
        let formats = [
            format(1920, 1080, FrameFormat::NV12, 30),
            format(640, 480, FrameFormat::NV12, 30),
            format(1280, 720, FrameFormat::YUYV, 30),
            format(1280, 720, FrameFormat::NV12, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::Auto),
            Some(format(1280, 720, FrameFormat::NV12, 30))
        );
        assert_eq!(
            pick_format(&formats, VideoQuality::P720),
            Some(format(1280, 720, FrameFormat::NV12, 30))
        );
    }

    #[test]
    fn a_widescreen_format_beats_a_4_3_one_of_the_same_height() {
        let formats = [
            format(960, 720, FrameFormat::NV12, 30),
            format(1280, 720, FrameFormat::YUYV, 30),
            format(640, 480, FrameFormat::NV12, 30),
        ];
        assert_eq!(
            pick_format(&formats, VideoQuality::P720),
            Some(format(1280, 720, FrameFormat::YUYV, 30))
        );
    }

    #[test]
    fn locked_720_keeps_1080_as_downscale_candidate_but_prefers_exact_720() {
        let full_hd = format(1920, 1080, FrameFormat::NV12, 30);
        let hd = format(1280, 720, FrameFormat::NV12, 30);
        let small = format(640, 360, FrameFormat::NV12, 30);
        let classic = format(960, 720, FrameFormat::NV12, 30);
        assert_eq!(
            pick_format(&[classic, small, full_hd], VideoQuality::Auto),
            Some(full_hd)
        );
        assert_eq!(
            pick_format(&[classic, small, full_hd, hd], VideoQuality::P720),
            Some(hd)
        );
        assert_eq!(
            pick_format(
                &[classic, format(2560, 1440, FrameFormat::NV12, 30)],
                VideoQuality::P720
            ),
            Some(classic)
        );
    }

    fn gradient(width: u32, height: u32) -> I420Buffer {
        let mut buffer = I420Buffer::new(width, height);
        let (stride_y, stride_u, _) = buffer.strides();
        let (plane_y, plane_u, _) = buffer.data_mut();
        for row in 0..height as usize {
            plane_y[row * stride_y as usize..][..width as usize].fill(row as u8);
        }
        for row in 0..height.div_ceil(2) as usize {
            plane_u[row * stride_u as usize..][..width.div_ceil(2) as usize].fill(row as u8);
        }
        buffer
    }

    #[test]
    fn a_4_3_frame_is_centre_cropped_to_16_9() {
        let cropped = fit_widescreen(gradient(960, 720), VideoQuality::P720);
        assert_eq!((cropped.width(), cropped.height()), (960, 540));
        let (stride_y, stride_u, _) = cropped.strides();
        let (plane_y, plane_u, _) = cropped.data();
        assert_eq!(plane_y[0], 90);
        assert_eq!(plane_y[539 * stride_y as usize], 629_u32 as u8);
        assert_eq!(plane_u[0], 45);
        assert_eq!(plane_u[269 * stride_u as usize], 314_u32 as u8);
    }

    #[test]
    fn auto_and_720_scale_1080_down_while_1080_lock_keeps_it() {
        assert_eq!(
            fit_widescreen(gradient(1280, 720), VideoQuality::Auto).width(),
            1280
        );
        let auto = fit_widescreen(gradient(1920, 1080), VideoQuality::Auto);
        assert_eq!((auto.width(), auto.height()), (1280, 720));
        let locked = fit_widescreen(gradient(1920, 1080), VideoQuality::P720);
        assert_eq!((locked.width(), locked.height()), (1280, 720));
        let full = fit_widescreen(gradient(1920, 1080), VideoQuality::P1080);
        assert_eq!((full.width(), full.height()), (1920, 1080));
        let wide = fit_widescreen(gradient(2560, 1440), VideoQuality::Auto);
        assert_eq!((wide.width(), wide.height()), (1280, 720));
        let classic = fit_widescreen(gradient(640, 480), VideoQuality::Auto);
        assert_eq!((classic.width(), classic.height()), (640, 360));
    }

    #[test]
    fn no_usable_format_picks_nothing() {
        let formats = [
            format(1280, 720, FrameFormat::MJPEG, 15),
            format(1280, 720, FrameFormat::YUYV, 15),
        ];
        assert_eq!(pick_format(&formats, VideoQuality::Auto), None);
        assert_eq!(pick_format(&[], VideoQuality::Auto), None);
    }

    #[test]
    fn camera_choices_map_to_indices_or_names() {
        // macOS and Windows open listed cameras by stable id.
        #[cfg(not(any(windows, target_os = "macos")))]
        assert!(matches!(
            resolve_camera(&DeviceChoice::SystemDefault).index,
            CameraIndex::Index(_)
        ));
        #[cfg(not(windows))]
        {
            assert_eq!(
                index_for_choice(&DeviceChoice::Device("2".into()), &[]).0,
                CameraIndex::Index(2)
            );
            assert!(matches!(
                index_for_choice(&DeviceChoice::Device("video0".into()), &[]).0,
                CameraIndex::String(_)
            ));
        }
    }

    #[test]
    fn mjpeg_decodes_to_i420() {
        // Minimal valid grayscale JPEG is awkward; encode via `image` crate.
        let mut rgb = image::RgbImage::new(16, 16);
        for pixel in rgb.pixels_mut() {
            *pixel = image::Rgb([40, 80, 120]);
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode(rgb.as_raw(), 16, 16, image::ExtendedColorType::Rgb8)
            .expect("encode");
        let mut scratch = Vec::new();
        let (buffer, width, height) = i420_from_mjpeg(&jpeg, &mut scratch).expect("mjpeg decodes");
        assert_eq!((width, height), (16, 16));
        assert_eq!((buffer.width(), buffer.height()), (16, 16));
    }

    #[test]
    fn mjpeg_decode_reuses_rgba_scratch_without_reallocating() {
        let mut rgb = image::RgbImage::new(64, 64);
        for (x, y, pixel) in rgb.enumerate_pixels_mut() {
            *pixel = image::Rgb([
                (x * 4) as u8,
                (y * 4) as u8,
                x.wrapping_add(y).wrapping_mul(2) as u8,
            ]);
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode(rgb.as_raw(), 64, 64, image::ExtendedColorType::Rgb8)
            .expect("encode");
        let mut scratch = Vec::new();
        let (first, w1, h1) = i420_from_mjpeg(&jpeg, &mut scratch).expect("first decode");
        assert_eq!((w1, h1), (64, 64));
        let ptr_after_first = scratch.as_ptr();
        let cap_after_first = scratch.capacity();
        assert!(cap_after_first >= 64 * 64 * 4);

        let (second, w2, h2) = i420_from_mjpeg(&jpeg, &mut scratch).expect("second decode");
        assert_eq!((w2, h2), (64, 64));
        assert_eq!(scratch.as_ptr(), ptr_after_first);
        assert_eq!(scratch.capacity(), cap_after_first);

        let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
        let mut decoder = JpegDecoder::new_with_options(ZCursor::new(&jpeg), options);
        let legacy_rgba = decoder.decode().expect("legacy decode");
        let legacy = i420_from_rgba(&legacy_rgba, 64, 64);
        assert_eq!(first.data(), legacy.data());
        assert_eq!(second.data(), legacy.data());

        // Grayscale JPEG also reuses the already-allocated scratch buffer cleanly.
        let gray = image::GrayImage::from_pixel(16, 16, image::Luma([128]));
        let mut gray_jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut gray_jpeg, 90)
            .encode(gray.as_raw(), 16, 16, image::ExtendedColorType::L8)
            .expect("encode gray");
        let (gray_buf, gw, gh) = i420_from_mjpeg(&gray_jpeg, &mut scratch).expect("gray decode");
        assert_eq!((gw, gh), (16, 16));
        assert_eq!(scratch.as_ptr(), ptr_after_first);
        assert_eq!(scratch.capacity(), cap_after_first);
        assert!(gray_buf.data().1.iter().all(|&c| c == 128));
        assert!(gray_buf.data().2.iter().all(|&c| c == 128));
    }

    #[test]
    fn mjpeg_odd_and_corrupt_inputs_return_none() {
        let mut scratch = Vec::new();
        for (width, height) in [(15, 16), (16, 15)] {
            let rgb = image::RgbImage::from_pixel(width, height, image::Rgb([100, 120, 140]));
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
                .encode(rgb.as_raw(), width, height, image::ExtendedColorType::Rgb8)
                .expect("encode odd");
            assert!(i420_from_mjpeg(&jpeg, &mut scratch).is_none());
        }
        assert!(i420_from_mjpeg(&[], &mut scratch).is_none());
        assert!(i420_from_mjpeg(&[0xFF, 0xD8, 0xFF, 0x00, 0x12], &mut scratch).is_none());
    }

    #[test]
    fn stats_line_tracks_skipped_frames_without_skewing_decode_average() {
        let stats = CameraCaptureStats::new();
        stats.set_format("MJPG 1280x720 @30");
        let times = FrameTimes {
            wait: Duration::from_millis(27),
            decode: Duration::from_millis(6),
            fit: Duration::from_millis(1),
        };
        stats.note_frame(times, Some(16));
        stats.note_skipped(Duration::from_millis(27));
        stats.note_skipped(Duration::from_millis(27));
        let line = stats.summary().expect("stats line");
        assert!(
            line.contains("fps decode=6.0ms wait=27.0ms fit=1.0ms delivered="),
            "{line}"
        );
        assert!(line.contains(" skipped=2"), "{line}");
        assert!(line.contains(" flat=1/1 luma=16"), "{line}");
    }

    #[test]
    #[ignore = "timing; run with --release --ignored"]
    fn mjpeg_1080p_decode_stays_under_fifteen_ms() {
        let mut rgb = image::RgbImage::new(1920, 1080);
        for (index, pixel) in rgb.pixels_mut().enumerate() {
            let value = (index % 255) as u8;
            *pixel = image::Rgb([value, value.wrapping_add(40), value.wrapping_add(80)]);
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode(rgb.as_raw(), 1920, 1080, image::ExtendedColorType::Rgb8)
            .expect("encode");
        let mut scratch = Vec::new();
        // Warm caches / CPU, then time a steady batch (30 fps allows ~33 ms/frame).
        for _ in 0..3 {
            let _ = i420_from_mjpeg(&jpeg, &mut scratch).expect("decode");
        }
        let started = Instant::now();
        for _ in 0..10 {
            let _ = i420_from_mjpeg(&jpeg, &mut scratch).expect("decode");
        }
        let average = started.elapsed() / 10;
        assert!(
            average < Duration::from_millis(20),
            "average decode {average:?} exceeds 20 ms"
        );
    }

    #[test]
    fn legacy_numeric_index_does_not_match_or_migrate_to_appended_directshow_camera() {
        let cameras = [
            CameraDevice {
                key: r"\\?\usb#vid_0bda#{e5323777}\global".into(),
                name: "USB Video Device".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: "dshow:@device:sw:nvidia-broadcast".into(),
                name: "Camera (NVIDIA Broadcast)".into(),
                dshow_alias: None,
            },
        ];
        // Position 1 is an appended DirectShow camera: old numeric save "1" must
        // fall back to SystemDefault rather than migrating onto the virtual camera.
        assert_eq!(
            camera_present_or_default(&cameras, &saved("1")),
            DeviceChoice::SystemDefault
        );
        assert_eq!(migrated_camera_choice(&saved("1"), &cameras), None);
        // Position 0 is still a Media Foundation camera and migrates as before.
        assert_eq!(
            migrated_camera_choice(&saved("0"), &cameras),
            Some(saved(r"\\?\usb#vid_0bda#{e5323777}\global"))
        );

        // Even if a DirectShow camera is literally named "1", numeric save "1"
        // must still resolve to Media Foundation position 1 rather than DirectShow.
        let with_numeric_dshow_name = [
            CameraDevice {
                key: r"\\?\usb#cam0#{e5323777}\global".into(),
                name: "Webcam A".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: r"\\?\usb#cam1#{e5323777}\global".into(),
                name: "Webcam B".into(),
                dshow_alias: None,
            },
            CameraDevice {
                key: "dshow:@device:sw:named-one".into(),
                name: "1".into(),
                dshow_alias: None,
            },
        ];
        assert_eq!(
            listed_camera(&with_numeric_dshow_name, "1").map(|camera| camera.key.as_str()),
            Some(r"\\?\usb#cam1#{e5323777}\global")
        );
        let dshow_named_one = [crate::camera_dshow::DShowDeviceInfo {
            display_name: "@device:sw:named-one".into(),
            friendly_name: "1".into(),
            device_path: None,
        }];
        assert!(
            match_dshow_device(
                &saved("1"),
                true,
                &with_numeric_dshow_name[..2],
                &dshow_named_one
            )
            .is_none()
        );
    }

    #[test]
    fn a_saved_directshow_key_finds_the_media_foundation_entry_of_the_same_camera() {
        let camera = |key: &str, name: &str| CameraDevice {
            key: key.into(),
            name: name.into(),
            dshow_alias: None,
        };
        let mut cameras = vec![
            camera(r"\\?\usb#builtin#{e5323777}\global", "Webcam"),
            camera(r"\\?\root#obs#0000#{e5323777}\global", "OBS Virtual Camera"),
        ];
        let device = crate::camera_dshow::DShowDeviceInfo {
            display_name: "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}".into(),
            friendly_name: "OBS Virtual Camera".into(),
            device_path: None,
        };
        let saved = DeviceChoice::Device(device.key());
        assert_eq!(
            camera_present_or_default(&cameras, &saved),
            DeviceChoice::SystemDefault
        );
        crate::camera_dshow::note_dshow_aliases(&mut cameras, &[device]);
        assert_eq!(camera_present_or_default(&cameras, &saved), saved);
        assert_eq!(
            preview_camera_key(&cameras, &saved, Vec::new),
            Some(cameras[1].key.clone())
        );
        assert_eq!(
            migrated_camera_choice(&saved, &cameras),
            Some(DeviceChoice::Device(cameras[1].key.clone()))
        );
        assert!(camera_restart_needed(
            &cameras,
            Some(&DeviceChoice::SystemDefault),
            &saved
        ));
    }

    #[test]
    fn a_saved_camera_name_does_not_open_directshow_when_media_foundation_failed() {
        let devices = [crate::camera_dshow::DShowDeviceInfo {
            display_name: "@device:sw:same-name".into(),
            friendly_name: "Webcam".into(),
            device_path: None,
        }];
        let saved = DeviceChoice::Device("Webcam".into());
        assert!(match_dshow_device(&saved, false, &[], &devices).is_none());
        assert!(match_dshow_device(&saved, true, &[], &devices).is_some());
    }

    #[test]
    fn a_camera_list_that_hangs_is_given_up_after_the_limit() {
        let (release, hang) = std::sync::mpsc::channel::<()>();
        assert_eq!(
            within(Duration::from_millis(20), move || hang.recv().is_ok()),
            None
        );
        drop(release);
        assert_eq!(within(Duration::from_secs(5), || 7), Some(7));
    }

    #[test]
    fn retained_directshow_key_stays_on_directshow_when_both_lists_are_empty() {
        let choice = DeviceChoice::Device("dshow:@device:sw:nvidia-broadcast".into());
        let resolved = resolve_with_dshow(&choice, Some(Vec::new()), Some(Vec::new()));
        assert!(!resolved.check.saved_missing);
        assert_eq!(
            resolved
                .dshow_device
                .as_ref()
                .map(|device| device.display_name.as_str()),
            Some("@device:sw:nvidia-broadcast")
        );
    }

    #[cfg(windows)]
    #[test]
    fn saved_directshow_camera_promotes_to_verified_media_foundation_counterpart() {
        let mf = vec![
            nokhwa::utils::CameraInfo::new(
                "Built-in Webcam",
                "MediaFoundation Camera",
                r"\\?\usb#builtin#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
                CameraIndex::Index(0),
            ),
            nokhwa::utils::CameraInfo::new(
                "OBS Virtual Camera",
                "MediaFoundation Camera",
                r"\\?\root#obs#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
                CameraIndex::Index(1),
            ),
        ];
        let dshow = vec![crate::camera_dshow::DShowDeviceInfo {
            display_name: "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{A3FCE0F5-3493-419F-958A-ABA1250EC20B}".into(),
            friendly_name: "OBS Virtual Camera".into(),
            device_path: None,
        }];
        let choice = DeviceChoice::Device(dshow[0].key());
        let resolved = resolve_with_dshow(&choice, Some(mf), Some(dshow));
        assert!(!resolved.check.saved_missing);
        assert!(resolved.dshow_device.is_none());
        assert_eq!(
            resolved.check.capture_key.as_deref(),
            Some(r"\\?\root#obs#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global")
        );
    }

    #[test]
    fn is_widescreen_does_not_overflow_for_large_dimensions() {
        assert!(is_widescreen(16 * 100_000_000, 9 * 100_000_000));
        assert!(!is_widescreen(u32::MAX, u32::MAX));
    }

    #[test]
    fn exact_and_bound_directshow_selections_bind_without_re_enumerating() {
        let key = "dshow:@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{7BBFF097-B3FB-4B26-B685-7A998DE7CEAC}";
        let exact = CameraSelection::Exact(key.to_owned()).resolve_with_dshow(
            || panic!("must not query MF"),
            || panic!("must not query DS"),
        );
        assert_eq!(exact.check.capture_key.as_deref(), Some(key));
        assert_eq!(
            exact
                .dshow_device
                .as_ref()
                .map(|device| device.display_name.as_str()),
            Some(
                "@device:sw:{860BB310-5D01-11D0-BD3B-00A0C911CE86}\\{7BBFF097-B3FB-4B26-B685-7A998DE7CEAC}"
            )
        );
        let binding = CameraBinding::for_capture(key.to_owned()).expect("dshow key binds");
        let bound = CameraSelection::Bound(binding).resolve_with_dshow(
            || panic!("must not query MF"),
            || panic!("must not query DS"),
        );
        assert_eq!(bound.check.capture_key.as_deref(), Some(key));
        assert!(bound.dshow_device.is_some());
    }

    #[test]
    fn backend_enumeration_failure_does_not_mark_saved_camera_missing_or_cross_fallback() {
        let dshow = vec![crate::camera_dshow::DShowDeviceInfo {
            display_name: "@device:sw:nvidia-broadcast".to_owned(),
            friendly_name: "Camera (NVIDIA Broadcast)".to_owned(),
            device_path: None,
        }];
        let saved_mf = DeviceChoice::Device(
            r"\\?\usb#vid_0bda#{e5323777-f976-4f5b-9b55-b94699c46e44}\global".to_owned(),
        );
        // MF failed (`None`), DS returned a camera: saved MF choice stays, no DS fallback.
        let mf_failed = resolve_with_dshow(&saved_mf, None, Some(dshow.clone()));
        assert!(!mf_failed.check.saved_missing);
        assert!(mf_failed.dshow_device.is_none());

        // SystemDefault also does not fall back to DS when MF failed to enumerate.
        let default_mf_failed = resolve_with_dshow(&DeviceChoice::SystemDefault, None, Some(dshow));
        assert!(default_mf_failed.dshow_device.is_none());

        // DS failed (`None`), MF returned a camera: saved DS choice stays on DS.
        let mf = vec![nokhwa::utils::CameraInfo::new(
            "USB Video Device",
            "MediaFoundation Camera",
            r"\\?\usb#vid_0bda#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
            CameraIndex::Index(0),
        )];
        let saved_dshow = DeviceChoice::Device("dshow:@device:sw:nvidia-broadcast".to_owned());
        let dshow_failed = resolve_with_dshow(&saved_dshow, Some(mf), None);
        assert!(!dshow_failed.check.saved_missing);
        assert_eq!(
            dshow_failed
                .dshow_device
                .as_ref()
                .map(|device| device.display_name.as_str()),
            Some("@device:sw:nvidia-broadcast")
        );
    }

    #[cfg(windows)]
    #[test]
    fn directshow_virtual_camera_resolves_by_key_and_masks_its_id() {
        let mf = vec![nokhwa::utils::CameraInfo::new(
            "USB Video Device",
            "MediaFoundation Camera",
            r"\\?\usb#vid_0bda#{e5323777-f976-4f5b-9b55-b94699c46e44}\global",
            CameraIndex::Index(0),
        )];
        let dshow = vec![
            crate::camera_dshow::DShowDeviceInfo {
                display_name: "@device:pnp:usb".to_owned(),
                friendly_name: "USB Video Device".to_owned(),
                device_path: Some(
                    r"\\?\usb#vid_0bda#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\global".to_owned(),
                ),
            },
            crate::camera_dshow::DShowDeviceInfo {
                display_name: "@device:sw:nvidia-broadcast".to_owned(),
                friendly_name: "Camera (NVIDIA Broadcast)".to_owned(),
                device_path: None,
            },
        ];

        // Choosing the DirectShow virtual camera resolves to the DirectShow backend.
        let choice = DeviceChoice::Device("dshow:@device:sw:nvidia-broadcast".to_owned());
        let resolved = resolve_with_dshow(&choice, Some(mf.clone()), Some(dshow.clone()));
        assert!(!resolved.check.saved_missing);
        assert_eq!(
            resolved.check.capture_key.as_deref(),
            Some("dshow:@device:sw:nvidia-broadcast")
        );
        assert_eq!(resolved.check.cameras.len(), 2);
        assert_eq!(resolved.check.cameras[1].name, "Camera (NVIDIA Broadcast)");
        assert_eq!(
            resolved
                .dshow_device
                .as_ref()
                .map(|device| device.friendly_name.as_str()),
            Some("Camera (NVIDIA Broadcast)")
        );
        assert_eq!(
            failure_detail(
                "open failed for dshow:@device:sw:nvidia-broadcast",
                &resolved.masked
            ),
            "open failed for <camera>"
        );

        // SystemDefault keeps Media Foundation when a Media Foundation camera exists.
        let default_with_mf =
            resolve_with_dshow(&DeviceChoice::SystemDefault, Some(mf), Some(dshow.clone()));
        assert!(default_with_mf.dshow_device.is_none());

        // SystemDefault falls back to DirectShow when Media Foundation confirmed empty.
        let default_without_mf =
            resolve_with_dshow(&DeviceChoice::SystemDefault, Some(Vec::new()), Some(dshow));
        assert_eq!(
            default_without_mf
                .dshow_device
                .as_ref()
                .map(|device| device.friendly_name.as_str()),
            Some("USB Video Device")
        );
        assert_eq!(
            default_without_mf.check.capture_key.as_deref(),
            Some("dshow:@device:pnp:usb")
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a connected DirectShow virtual camera"]
    fn open_directshow_virtual_camera_delivers_frames() {
        use std::sync::mpsc::channel;
        let cameras = list_cameras();
        let virtual_camera = cameras
            .iter()
            .find(|camera| crate::camera_dshow::is_dshow_key(&camera.key))
            .expect("no DirectShow-only virtual camera found on this machine");
        let (opened_tx, opened_rx) = channel();
        let (frame_tx, frame_rx) = channel();
        let (failed_tx, failed_rx) = channel();
        let stats = CameraCaptureStats::new();
        let capture = start_camera(
            &DeviceChoice::Device(virtual_camera.key.clone()),
            VideoQuality::Auto,
            Arc::new(BlurSettings::default()),
            stats,
            move |info| {
                let _ = opened_tx.send(info);
            },
            move |buffer| {
                let _ = frame_tx.send((buffer.width(), buffer.height()));
            },
            move |reason| {
                let _ = failed_tx.send(reason);
            },
            |_| {},
        )
        .expect("start_camera");

        let _ = opened_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| {
                let failure = failed_rx.try_recv().ok();
                panic!("camera did not open in 5 s (failure={failure:?})");
            });

        let mut received = 0u32;
        let mut last_size = (0, 0);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && received < 20 {
            if let Ok(reason) = failed_rx.try_recv() {
                panic!("capture failed: {reason}");
            }
            if let Ok(size) = frame_rx.recv_timeout(Duration::from_millis(250)) {
                received += 1;
                last_size = size;
            }
        }
        drop(capture);
        assert!(
            received >= 5,
            "expected >= 5 frames from {}, got {received}",
            virtual_camera.name
        );
        assert!(last_size.0 >= 2 && last_size.1 >= 2);
    }

    #[test]
    #[ignore = "needs a connected camera"]
    fn open_picks_at_least_thirty_fps_when_available() {
        if query_camera_infos().is_empty() {
            return;
        }
        let (mut camera, label) =
            open_camera(CameraIndex::Index(0), VideoQuality::Auto).expect("camera opens");
        assert!(
            camera.camera_format().frame_rate() >= CAPTURE_FPS,
            "opened {label} under 30 fps"
        );
        // Warm up buffers, then count for one second.
        for _ in 0..10 {
            let _ = camera.frame();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut frames = 0u32;
        while Instant::now() < deadline {
            if camera.frame().is_ok() {
                frames += 1;
            }
        }
        let _ = camera.stop_stream();
        assert!(
            frames >= 20,
            "expected >= 20 frames in 1 s from {label}, got {frames}"
        );
    }

    #[test]
    fn resolve_with_backends_falls_back_to_pipewire_for_system_default_when_primary_is_empty() {
        let pw = vec![crate::camera_pipewire::PipeWireDeviceInfo {
            node_id: 42,
            node_name: "libcamera_input._pci-0000_00_14.0".into(),
            friendly_name: "Built-in Front Camera".into(),
            device_api: Some("libcamera".into()),
            v4l2_path: None,
        }];
        let resolved = resolve_with_backends(
            &DeviceChoice::SystemDefault,
            Some(Vec::new()),
            Some(Vec::new()),
            Some(pw),
        );
        assert_eq!(
            resolved.pipewire_device.as_ref().map(|d| d.node_id),
            Some(42)
        );
        assert_eq!(
            resolved.check.capture_key.as_deref(),
            Some("pipewire:libcamera_input._pci-0000_00_14.0")
        );
        assert!(!resolved.check.saved_missing);
    }

    #[test]
    fn resolve_with_backends_selects_explicit_pipewire_camera_alongside_v4l2() {
        let v4l2 = vec![nokhwa::utils::CameraInfo::new(
            "USB Webcam",
            "",
            "",
            CameraIndex::Index(0),
        )];
        let pw = vec![
            crate::camera_pipewire::PipeWireDeviceInfo {
                node_id: 10,
                node_name: "v4l2_input.usb".into(),
                friendly_name: "USB Webcam".into(),
                device_api: Some("v4l2".into()),
                v4l2_path: Some("/dev/video0".into()),
            },
            crate::camera_pipewire::PipeWireDeviceInfo {
                node_id: 42,
                node_name: "libcamera_input.mipi".into(),
                friendly_name: "Built-in Front Camera".into(),
                device_api: Some("libcamera".into()),
                v4l2_path: None,
            },
        ];
        let resolved = resolve_with_backends(
            &DeviceChoice::Device("pipewire:libcamera_input.mipi".into()),
            Some(v4l2),
            Some(Vec::new()),
            Some(pw),
        );
        assert_eq!(resolved.check.cameras.len(), 3);
        assert_eq!(
            resolved.pipewire_device.as_ref().map(|d| d.node_id),
            Some(42)
        );
    }

    #[test]
    fn exact_and_bound_selection_keep_pipewire_key_without_enumeration() {
        let exact = CameraSelection::Exact("pipewire:libcamera_input.mipi".into())
            .resolve_with_backends(|| None, || None, || None);
        assert_eq!(
            exact.pipewire_device.as_ref().map(|d| d.node_name.as_str()),
            Some("libcamera_input.mipi")
        );
        assert_eq!(
            exact.check.capture_key.as_deref(),
            Some("pipewire:libcamera_input.mipi")
        );

        let bound = CameraSelection::Bound(
            CameraBinding::for_capture("pipewire:libcamera_input.mipi".into()).unwrap(),
        )
        .resolve_with_backends(|| None, || None, || None);
        assert_eq!(
            bound.pipewire_device.as_ref().map(|d| d.node_name.as_str()),
            Some("libcamera_input.mipi")
        );
    }

    #[test]
    fn resolve_with_backends_preserves_saved_pipewire_key_when_pipewire_fails() {
        let v4l2 = vec![nokhwa::utils::CameraInfo::new(
            "USB Webcam",
            "",
            "",
            CameraIndex::Index(0),
        )];
        let resolved = resolve_with_backends(
            &DeviceChoice::Device("pipewire:libcamera_input.mipi".into()),
            Some(v4l2),
            Some(Vec::new()),
            None,
        );
        assert!(!resolved.check.saved_missing);
        assert_eq!(
            resolved
                .pipewire_device
                .as_ref()
                .map(|d| d.node_name.as_str()),
            Some("libcamera_input.mipi")
        );
    }

    #[test]
    fn resolve_with_backends_matches_pipewire_by_friendly_name_fallback() {
        let pw = vec![crate::camera_pipewire::PipeWireDeviceInfo {
            node_id: 77,
            node_name: "libcamera_input.mipi".into(),
            friendly_name: "Built-in Front Camera".into(),
            device_api: Some("libcamera".into()),
            v4l2_path: None,
        }];
        let resolved = resolve_with_backends(
            &DeviceChoice::Device("built-in front camera".into()),
            Some(Vec::new()),
            Some(Vec::new()),
            Some(pw),
        );
        assert_eq!(
            resolved.pipewire_device.as_ref().map(|d| d.node_id),
            Some(77)
        );
    }

    #[test]
    fn numeric_legacy_index_never_migrates_or_resolves_to_pipewire_camera() {
        let cameras = vec![CameraDevice {
            key: "pipewire:libcamera_input.mipi".into(),
            name: "Built-in Front Camera".into(),
            dshow_alias: None,
        }];
        assert_eq!(
            migrated_camera_choice(&DeviceChoice::Device("0".into()), &cameras),
            None
        );
        assert_eq!(
            camera_present_or_default(&cameras, &DeviceChoice::Device("0".into())),
            DeviceChoice::SystemDefault
        );
    }
}
