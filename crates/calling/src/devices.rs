use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use libwebrtc::peer_connection_factory::PeerConnectionFactory;
use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;

pub const DEFAULT_DEVICE_LABEL: &str = "Default device";
const SYSTEM_ALIAS_PREFIXES: [&str; 3] = ["default", "communication", "sysdefault"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub index: u16,
    pub guid: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DeviceChoice {
    #[default]
    SystemDefault,
    Device(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub choice: DeviceChoice,
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceLists {
    pub inputs: Vec<AudioDevice>,
    pub outputs: Vec<AudioDevice>,
}

impl AudioDevice {
    pub fn key(&self) -> String {
        if self.guid.is_empty() {
            self.name.clone()
        } else {
            self.guid.clone()
        }
    }

    fn is_system_alias(&self) -> bool {
        let name = self.name.to_lowercase();
        let guid = self.guid.to_lowercase();
        SYSTEM_ALIAS_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix) || guid == *prefix)
    }
}

pub fn menu_entries(devices: &[AudioDevice]) -> Vec<DeviceEntry> {
    let default_entry = DeviceEntry {
        choice: DeviceChoice::SystemDefault,
        label: DEFAULT_DEVICE_LABEL.to_owned(),
    };
    let named = devices
        .iter()
        .filter(|device| !device.is_system_alias() && !device.name.trim().is_empty())
        .map(|device| DeviceEntry {
            choice: DeviceChoice::Device(device.key()),
            label: device.name.clone(),
        });
    std::iter::once(default_entry).chain(named).collect()
}

impl DeviceLists {
    pub fn input_entries(&self) -> Vec<DeviceEntry> {
        menu_entries(&self.inputs)
    }

    pub fn output_entries(&self) -> Vec<DeviceEntry> {
        menu_entries(&self.outputs)
    }
}

static FACTORY: OnceLock<PeerConnectionFactory> = OnceLock::new();

pub fn shared_factory() -> PeerConnectionFactory {
    FACTORY.get_or_init(PeerConnectionFactory::default).clone()
}

/// Initializes the shared `PeerConnectionFactory` on a blocking thread on first
/// use so one-time platform probes (such as the Linux VA-API DRM subprocess
/// probe) do not stall a Tokio async worker thread.
pub async fn shared_factory_async() -> PeerConnectionFactory {
    if let Some(factory) = FACTORY.get() {
        return factory.clone();
    }
    tokio::task::spawn_blocking(shared_factory)
        .await
        .expect("peer connection factory initialization panicked")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    Capture,
    Render,
}

/// Endpoint id of the Windows default audio device (preferring eConsole to match the Windows
/// taskbar switcher and AdmProxy::SystemDefaultFor, with fallback to eCommunications).
#[cfg(windows)]
pub fn system_default_id(flow: Flow) -> Option<String> {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let id = default_endpoint_id(flow);
    if initialized {
        unsafe { CoUninitialize() };
    }
    id
}

#[cfg(windows)]
fn default_endpoint_id(flow: Flow) -> Option<String> {
    use windows::Win32::Media::Audio::{
        IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eCommunications, eConsole, eRender,
    };
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
    let data_flow = match flow {
        Flow::Capture => eCapture,
        Flow::Render => eRender,
    };
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(data_flow, eConsole)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(data_flow, eCommunications))
            .ok()?;
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        text
    }
}

#[cfg(not(windows))]
pub fn system_default_id(_flow: Flow) -> Option<String> {
    None
}

pub fn resolve_index(
    devices: &[AudioDevice],
    choice: &DeviceChoice,
    system_default: Option<&str>,
) -> Option<u16> {
    match choice {
        DeviceChoice::SystemDefault => system_default
            .and_then(|id| {
                devices
                    .iter()
                    .find(|device| device.guid.eq_ignore_ascii_case(id))
            })
            .or_else(|| devices.iter().find(|device| device.is_system_alias()))
            .or(devices.first())
            .map(|device| device.index),
        DeviceChoice::Device(key) => devices
            .iter()
            .find(|device| device.key().eq_ignore_ascii_case(key))
            .map(|device| device.index),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedDevice {
    pub index: u16,
    pub key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reselect {
    Keep,
    Select(u16),
    FallBack(u16),
}

pub fn applied_device(
    devices: &[AudioDevice],
    choice: &DeviceChoice,
    system_default: Option<&str>,
) -> Option<AppliedDevice> {
    let index = resolve_index(devices, choice, system_default)?;
    device_at(devices, index)
}

fn device_at(devices: &[AudioDevice], index: u16) -> Option<AppliedDevice> {
    devices
        .iter()
        .find(|device| device.index == index)
        .map(|device| AppliedDevice {
            index,
            key: device.key(),
        })
}

pub fn reselect(
    applied: Option<&AppliedDevice>,
    devices: &[AudioDevice],
    choice: &DeviceChoice,
    system_default: Option<&str>,
) -> Reselect {
    let unchanged = |index: u16| device_at(devices, index).as_ref() == applied;
    match resolve_index(devices, choice, system_default) {
        Some(index) if unchanged(index) => Reselect::Keep,
        Some(index) => Reselect::Select(index),
        None => match resolve_index(devices, &DeviceChoice::SystemDefault, system_default) {
            Some(index) if !unchanged(index) && matches!(choice, DeviceChoice::Device(_)) => {
                Reselect::FallBack(index)
            }
            _ => Reselect::Keep,
        },
    }
}

/// Names the device that went away. `None` when the saved device was already missing before
/// the change: it was the system default all along, so nothing is announced.
pub fn disconnect_notice(
    previous: &[AudioDevice],
    choice: &DeviceChoice,
    fallback: Option<&AudioDevice>,
) -> Option<String> {
    let lost = &listed(previous, choice)?.name;
    Some(match fallback {
        Some(device) => crate::notices::notice_with_two_details(
            crate::notices::DEVICE_DISCONNECTED_USING_NOTICE,
            lost,
            &device.name,
        ),
        None => {
            crate::notices::notice_with_detail(crate::notices::DEVICE_DISCONNECTED_NOTICE, lost)
        }
    })
}

fn listed<'a>(devices: &'a [AudioDevice], choice: &DeviceChoice) -> Option<&'a AudioDevice> {
    let DeviceChoice::Device(key) = choice else {
        return None;
    };
    devices
        .iter()
        .find(|device| device.key().eq_ignore_ascii_case(key))
}

/// The device to use for a saved choice. Saved keys go stale (a macOS AudioDeviceID changes
/// when a device reconnects), and Teams uses the system default for a saved device that is not
/// present, without a message. The saved key itself stays: where the key is stable (Windows
/// endpoint ids, Linux device names) the device is used again once it is back. On macOS the
/// returning device usually gets a new AudioDeviceID, so it has to be picked again. An empty
/// list means the devices could not be listed, so the choice is kept.
pub fn present_or_default(devices: &[AudioDevice], choice: &DeviceChoice) -> DeviceChoice {
    match choice {
        DeviceChoice::Device(_) if !devices.is_empty() && listed(devices, choice).is_none() => {
            DeviceChoice::SystemDefault
        }
        _ => choice.clone(),
    }
}

/// The menu row for the device a saved choice uses: the listed device under its own key (a
/// saved key may differ in case), or the system default when the saved device is missing or
/// is a system alias the menu hides. An empty list keeps the choice, as `present_or_default`.
pub fn in_use(devices: &[AudioDevice], choice: &DeviceChoice) -> DeviceChoice {
    match listed(devices, choice) {
        Some(device) if device.is_system_alias() => DeviceChoice::SystemDefault,
        Some(device) => DeviceChoice::Device(device.key()),
        None => present_or_default(devices, choice),
    }
}

/// The microphone our own capture opens, with the device name it is matched by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureInput {
    pub choice: DeviceChoice,
    pub label: Option<String>,
}

pub fn capture_input(devices: &[AudioDevice], choice: &DeviceChoice) -> CaptureInput {
    let choice = present_or_default(devices, choice);
    let label = listed(devices, &choice).map(|device| device.name.clone());
    CaptureInput { choice, label }
}

/// The input to select when `wanted` replaces `current`. `None` when nothing changes: a missing
/// saved device while the system default already runs leaves the running default alone.
pub fn input_switch(
    devices: &[AudioDevice],
    current: &DeviceChoice,
    wanted: &DeviceChoice,
) -> Option<DeviceChoice> {
    let target = present_or_default(devices, wanted);
    let missing = target != *wanted;
    let running_default = present_or_default(devices, current) == DeviceChoice::SystemDefault;
    (!(missing && running_default)).then_some(target)
}

/// The ADM index for a saved choice; a missing device resolves to the system default.
pub fn input_index(
    devices: &[AudioDevice],
    choice: &DeviceChoice,
    system_default: Option<&str>,
) -> Option<u16> {
    resolve_index(
        devices,
        &present_or_default(devices, choice),
        system_default,
    )
}

/// A picked device the cached list does not know, e.g. one plugged in just now: list the
/// devices again before deciding.
pub fn unknown_device(devices: &[AudioDevice], choice: &DeviceChoice) -> bool {
    matches!(choice, DeviceChoice::Device(_)) && listed(devices, choice).is_none()
}

/// Whether the call report gets the "saved microphone not present" line: once, when the
/// choice changes to a missing device.
pub fn missing_input_reported(
    devices: &[AudioDevice],
    previous: &DeviceChoice,
    choice: &DeviceChoice,
) -> bool {
    choice != previous && present_or_default(devices, choice) != *choice
}

/// The app's own device for computer sound, which is no microphone to pick.
fn is_sound_tap(name: &str) -> bool {
    #[cfg(target_os = "macos")]
    return name.contains(crate::loopback_macos::DEVICE_NAME);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
        false
    }
}

fn enumerate(factory: &PeerConnectionFactory) -> DeviceLists {
    let inputs = (0..factory.recording_devices().max(0) as u16)
        .map(|index| AudioDevice {
            index,
            guid: factory.recording_device_guid(index),
            name: factory.recording_device_name(index),
        })
        .filter(|device| !is_sound_tap(&device.name))
        .collect();
    let outputs = (0..factory.playout_devices().max(0) as u16)
        .map(|index| AudioDevice {
            index,
            guid: factory.playout_device_guid(index),
            name: factory.playout_device_name(index),
        })
        .collect();
    DeviceLists { inputs, outputs }
}

pub fn list_devices(factory: &PeerConnectionFactory) -> DeviceLists {
    if !factory.acquire_platform_adm() {
        return DeviceLists::default();
    }
    let lists = enumerate(factory);
    factory.release_platform_adm();
    lists
}

fn default_for(choice: &DeviceChoice, flow: Flow) -> Option<String> {
    (*choice == DeviceChoice::SystemDefault)
        .then(|| system_default_id(flow))
        .flatten()
}

pub fn device_switch_applied(selected: bool, started: bool) -> bool {
    selected && started
}

pub fn input_for_capture(factory: &PeerConnectionFactory, choice: &DeviceChoice) -> CaptureInput {
    capture_input(&enumerate(factory).inputs, choice)
}

pub fn select_input(factory: &PeerConnectionFactory, choice: &DeviceChoice) -> bool {
    let inputs = enumerate(factory).inputs;
    let target = present_or_default(&inputs, choice);
    let Some(index) = input_index(
        &inputs,
        choice,
        default_for(&target, Flow::Capture).as_deref(),
    ) else {
        return false;
    };
    select_input_index(factory, index)
}

#[cfg(windows)]
fn pause_for_endpoint_retry() {
    let pause = || std::thread::sleep(std::time::Duration::from_millis(150));
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::block_in_place(pause);
    } else {
        pause();
    }
}

/// PulseAudio's capture stream stays in "creating" for its whole 9s wait if a second
/// `StartRecording` arrives before the first one is ready. One open is enough.
const CAPTURE_SETTLE: Duration = Duration::from_secs(2);

static CAPTURE_STARTED: Mutex<Option<(Instant, AudioDevice)>> = Mutex::new(None);

fn last_capture() -> std::sync::MutexGuard<'static, Option<(Instant, AudioDevice)>> {
    CAPTURE_STARTED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Whether `device` was opened a moment ago. Another device is always opened at once.
fn capture_still_settling(
    started: Option<&(Instant, AudioDevice)>,
    device: &AudioDevice,
    now: Instant,
) -> bool {
    started.is_some_and(|(started, opened)| {
        opened == device && now.saturating_duration_since(*started) < CAPTURE_SETTLE
    })
}

pub fn select_input_index(factory: &PeerConnectionFactory, index: u16) -> bool {
    // The call records later (`mic_start`). Starting here, while recording is still
    // off, only to stop and start again once the saved device is applied, is the
    // 9s PulseAudio timeout.
    if !factory.adm_recording_enabled() {
        return factory.set_recording_device(index);
    }
    let device = AudioDevice {
        index,
        guid: factory.recording_device_guid(index),
        name: factory.recording_device_name(index),
    };
    if cfg!(target_os = "linux")
        && factory.recording_is_initialized()
        && capture_still_settling(last_capture().as_ref(), &device, Instant::now())
    {
        return true;
    }
    if factory.recording_is_initialized() {
        factory.stop_recording();
    }
    let selected = factory.set_recording_device(index);
    let started = factory.init_recording() && factory.start_recording();
    *last_capture() = (selected && started).then(|| (Instant::now(), device));
    #[cfg(windows)]
    let started = if selected && !started {
        // Bluetooth headsets (HFP/A2DP profile switch) can momentarily reject Init/StartRecording.
        pause_for_endpoint_retry();
        factory.stop_recording();
        let reselected = factory.set_recording_device(index);
        reselected && factory.init_recording() && factory.start_recording()
    } else {
        started
    };
    #[cfg(windows)]
    return device_switch_applied(selected, started);
    #[cfg(not(windows))]
    {
        let _ = started;
        selected
    }
}

pub fn select_output(factory: &PeerConnectionFactory, choice: &DeviceChoice) -> bool {
    let Some(index) = resolve_index(
        &enumerate(factory).outputs,
        choice,
        default_for(choice, Flow::Render).as_deref(),
    ) else {
        return false;
    };
    select_output_index(factory, index)
}

pub fn select_output_index(factory: &PeerConnectionFactory, index: u16) -> bool {
    if !factory.adm_playout_enabled() {
        return factory.set_playout_device(index);
    }
    start_playout_with_retry(|| {
        // Playout that has not started yet has nothing to tear down. Stopping it anyway makes the
        // voice engine's own init open the speakers a second time.
        if factory.playout_is_initialized() {
            factory.stop_playout();
        }
        let selected = factory.set_playout_device(index);
        let started = factory.init_playout() && factory.start_playout();
        (selected, started)
    })
}

fn start_playout_with_retry(mut attempt: impl FnMut() -> (bool, bool)) -> bool {
    let (selected, started) = attempt();
    if device_switch_applied(selected, started) {
        return true;
    }
    // Bluetooth A2DP/HFP endpoint renegotiation can briefly reject startup.
    #[cfg(windows)]
    pause_for_endpoint_retry();
    let (selected, started) = attempt();
    device_switch_applied(selected, started)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(index: u16, name: &str, guid: &str) -> AudioDevice {
        AudioDevice {
            index,
            guid: guid.into(),
            name: name.into(),
        }
    }

    #[test]
    fn a_capture_that_just_started_is_left_alone_for_two_seconds() {
        let start = Instant::now();
        let headset = device(1, "Headset", "headset");
        let opened = (start, headset.clone());
        let settling =
            |device: &AudioDevice, now| capture_still_settling(Some(&opened), device, now);
        assert!(settling(&headset, start));
        assert!(settling(&headset, start + Duration::from_millis(1900)));
        assert!(!settling(&headset, start + CAPTURE_SETTLE));
        assert!(!settling(&device(2, "Webcam", "webcam"), start));
        assert!(!capture_still_settling(None, &headset, start));
    }

    #[test]
    fn default_device_comes_first_and_aliases_are_dropped() {
        let devices = [
            device(0, "Headset Microphone", "{b}"),
            device(1, "Default - Headset Microphone", "{a}"),
            device(2, "Communication - Headset Microphone", "{c}"),
            device(3, "Webcam Microphone", "{w}"),
        ];
        let entries = menu_entries(&devices);
        let labels: Vec<&str> = entries.iter().map(|entry| entry.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Default device", "Headset Microphone", "Webcam Microphone"]
        );
        assert_eq!(entries[0].choice, DeviceChoice::SystemDefault);
        assert_eq!(entries[1].choice, DeviceChoice::Device("{b}".into()));
    }

    #[test]
    fn no_devices_still_offers_the_default_entry() {
        let entries = menu_entries(&[]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].label, DEFAULT_DEVICE_LABEL);
    }

    #[test]
    fn linux_default_names_are_aliases() {
        let devices = [
            device(0, "default", "default"),
            device(1, "sysdefault:CARD=PCH", "x"),
            device(2, "USB Audio", "usb"),
        ];
        let labels: Vec<String> = menu_entries(&devices)
            .into_iter()
            .map(|entry| entry.label)
            .collect();
        assert_eq!(labels, ["Default device", "USB Audio"]);
    }

    #[test]
    fn devices_without_a_guid_are_keyed_by_name() {
        let devices = [
            device(0, "default: Speakers", ""),
            device(1, "Speakers", ""),
            device(2, "Headset", ""),
        ];
        let entries = menu_entries(&devices);
        assert_eq!(entries[1].choice, DeviceChoice::Device("Speakers".into()));
        assert_eq!(
            resolve_index(&devices, &DeviceChoice::Device("Headset".into()), None),
            Some(2)
        );
        assert_eq!(
            resolve_index(&devices, &DeviceChoice::Device("Gone".into()), None),
            None
        );
    }

    #[test]
    fn the_system_default_resolves_to_the_alias_or_the_first_device() {
        let with_alias = [device(0, "USB", "u"), device(1, "default: USB", "")];
        assert_eq!(
            resolve_index(&with_alias, &DeviceChoice::SystemDefault, None),
            Some(1)
        );
        let without_alias = [device(0, "Speakers", "s"), device(1, "Headset", "h")];
        assert_eq!(
            resolve_index(&without_alias, &DeviceChoice::SystemDefault, None),
            Some(0)
        );
        assert_eq!(resolve_index(&[], &DeviceChoice::SystemDefault, None), None);
    }

    #[test]
    fn the_system_default_follows_the_platform_default_endpoint() {
        let devices = [
            device(0, "Speakers (Realtek)", "{0.0.0.00000000}.{aaaa}"),
            device(1, "Headset Earphone", "{0.0.0.00000000}.{BBBB}"),
        ];
        let headset = Some("{0.0.0.00000000}.{bbbb}");
        assert_eq!(
            resolve_index(&devices, &DeviceChoice::SystemDefault, headset),
            Some(1)
        );
        assert_eq!(
            resolve_index(
                &devices,
                &DeviceChoice::SystemDefault,
                Some("{0.0.0.00000000}.{gone}")
            ),
            Some(0)
        );
        assert_eq!(
            resolve_index(
                &devices,
                &DeviceChoice::Device("{0.0.0.00000000}.{aaaa}".into()),
                headset
            ),
            Some(0)
        );
        assert_eq!(
            resolve_index(
                &devices,
                &DeviceChoice::Device("{0.0.0.00000000}.{BBBB}".into()),
                None
            ),
            Some(1)
        );
    }

    #[test]
    fn playout_retries_once_and_requires_both_selection_and_startup() {
        for (outcomes, expected) in [
            (vec![(true, true)], true),
            (vec![(true, false), (true, true)], true),
            (vec![(true, false), (true, false)], false),
            (vec![(false, true), (false, true)], false),
        ] {
            let mut attempts = outcomes.into_iter();
            assert_eq!(
                start_playout_with_retry(|| attempts.next().unwrap()),
                expected
            );
            assert_eq!(attempts.next(), None);
        }
    }

    #[test]
    fn a_device_switch_counts_only_when_audio_starts() {
        assert!(!device_switch_applied(true, false));
        assert!(device_switch_applied(true, true));
        assert!(!device_switch_applied(false, true));
    }

    fn headset_lists() -> (Vec<AudioDevice>, Vec<AudioDevice>) {
        let before = vec![device(0, "Speakers", "{s}")];
        let after = vec![device(0, "Speakers", "{s}"), device(1, "Headset", "{h}")];
        (before, after)
    }

    #[test]
    fn the_default_moving_to_a_new_headset_selects_it() {
        let (before, after) = headset_lists();
        let applied = applied_device(&before, &DeviceChoice::SystemDefault, Some("{s}"));
        assert_eq!(
            reselect(
                applied.as_ref(),
                &after,
                &DeviceChoice::SystemDefault,
                Some("{h}")
            ),
            Reselect::Select(1)
        );
    }

    #[test]
    fn nothing_changed_keeps_the_device_running() {
        let (_, after) = headset_lists();
        let applied = applied_device(&after, &DeviceChoice::SystemDefault, Some("{h}"));
        assert_eq!(
            reselect(
                applied.as_ref(),
                &after,
                &DeviceChoice::SystemDefault,
                Some("{h}")
            ),
            Reselect::Keep
        );
        let explicit = DeviceChoice::Device("{h}".into());
        let applied = applied_device(&after, &explicit, Some("{s}"));
        assert_eq!(
            reselect(applied.as_ref(), &after, &explicit, Some("{s}")),
            Reselect::Keep
        );
    }

    #[test]
    fn unplugging_the_selected_headset_falls_back_and_returns_when_it_comes_back() {
        let (before, after) = headset_lists();
        let explicit = DeviceChoice::Device("{h}".into());
        let applied = applied_device(&after, &explicit, Some("{h}"));
        assert_eq!(
            reselect(applied.as_ref(), &before, &explicit, Some("{s}")),
            Reselect::FallBack(0)
        );
        let fallen_back = applied_device(&before, &DeviceChoice::SystemDefault, Some("{s}"));
        assert_eq!(
            reselect(fallen_back.as_ref(), &before, &explicit, Some("{s}")),
            Reselect::Keep
        );
        assert_eq!(
            reselect(fallen_back.as_ref(), &after, &explicit, Some("{s}")),
            Reselect::Select(1)
        );
    }

    #[test]
    fn a_shifted_index_with_the_same_key_is_reselected() {
        let explicit = DeviceChoice::Device("{h}".into());
        let before = [device(0, "Speakers", "{s}"), device(1, "Headset", "{h}")];
        let after = [
            device(0, "Dock", "{d}"),
            device(1, "Speakers", "{s}"),
            device(2, "Headset", "{h}"),
        ];
        let applied = applied_device(&before, &explicit, None);
        assert_eq!(
            reselect(applied.as_ref(), &after, &explicit, None),
            Reselect::Select(2)
        );
    }

    #[test]
    fn a_removed_default_selects_the_new_default() {
        let (before, after) = headset_lists();
        let applied = applied_device(&after, &DeviceChoice::SystemDefault, Some("{h}"));
        assert_eq!(
            reselect(
                applied.as_ref(),
                &before,
                &DeviceChoice::SystemDefault,
                Some("{s}")
            ),
            Reselect::Select(0)
        );
    }

    #[test]
    fn the_notice_names_both_devices() {
        let (before, after) = headset_lists();
        let explicit = DeviceChoice::Device("{h}".into());
        assert_eq!(
            disconnect_notice(&after, &explicit, before.first()),
            Some(crate::notices::notice_with_two_details(
                crate::notices::DEVICE_DISCONNECTED_USING_NOTICE,
                "Headset",
                "Speakers"
            ))
        );
    }

    fn stale_mac_lists() -> Vec<AudioDevice> {
        vec![
            device(0, "MacBook Pro Microphone", "73"),
            device(1, "USB Headset", "81"),
        ]
    }

    #[test]
    fn a_saved_device_that_is_not_present_is_the_system_default() {
        let devices = stale_mac_lists();
        assert_eq!(
            present_or_default(&devices, &DeviceChoice::Device("55".into())),
            DeviceChoice::SystemDefault
        );
        assert_eq!(
            present_or_default(&devices, &DeviceChoice::Device("81".into())),
            DeviceChoice::Device("81".into())
        );
        assert_eq!(
            present_or_default(&devices, &DeviceChoice::SystemDefault),
            DeviceChoice::SystemDefault
        );
    }

    #[test]
    fn an_empty_device_list_keeps_the_saved_device() {
        assert_eq!(
            present_or_default(&[], &DeviceChoice::Device("55".into())),
            DeviceChoice::Device("55".into())
        );
    }

    #[test]
    fn the_menu_ticks_the_row_of_the_device_in_use() {
        let mut devices = stale_mac_lists();
        devices.push(device(2, "default", "default"));
        let ticked = |choice: &str| in_use(&devices, &DeviceChoice::Device(choice.into()));
        assert_eq!(ticked("81"), DeviceChoice::Device("81".into()));
        assert_eq!(ticked("55"), DeviceChoice::SystemDefault);
        assert_eq!(ticked("DEFAULT"), DeviceChoice::SystemDefault);
        assert_eq!(
            in_use(&devices, &DeviceChoice::SystemDefault),
            DeviceChoice::SystemDefault
        );
        assert_eq!(
            in_use(&[], &DeviceChoice::Device("55".into())),
            DeviceChoice::Device("55".into())
        );
        let keys: Vec<DeviceChoice> = menu_entries(&devices)
            .into_iter()
            .map(|entry| entry.choice)
            .collect();
        assert!(keys.contains(&ticked("81")));
        assert!(keys.contains(&ticked("55")));
    }

    #[test]
    fn software_audio_captures_the_default_for_a_missing_device() {
        let devices = stale_mac_lists();
        assert_eq!(
            capture_input(&devices, &DeviceChoice::Device("55".into())),
            CaptureInput {
                choice: DeviceChoice::SystemDefault,
                label: None,
            }
        );
        assert_eq!(
            capture_input(&devices, &DeviceChoice::Device("81".into())),
            CaptureInput {
                choice: DeviceChoice::Device("81".into()),
                label: Some("USB Headset".into()),
            }
        );
        assert_eq!(
            capture_input(&devices, &DeviceChoice::SystemDefault),
            CaptureInput {
                choice: DeviceChoice::SystemDefault,
                label: None,
            }
        );
    }

    #[test]
    fn a_missing_saved_device_does_not_touch_a_default_that_already_runs() {
        let devices = stale_mac_lists();
        let missing = DeviceChoice::Device("55".into());
        assert_eq!(
            input_switch(&devices, &DeviceChoice::SystemDefault, &missing),
            None
        );
        assert_eq!(
            input_switch(&devices, &DeviceChoice::Device("81".into()), &missing),
            Some(DeviceChoice::SystemDefault)
        );
        assert_eq!(
            input_switch(
                &devices,
                &DeviceChoice::SystemDefault,
                &DeviceChoice::Device("81".into())
            ),
            Some(DeviceChoice::Device("81".into()))
        );
        assert_eq!(
            input_switch(
                &devices,
                &DeviceChoice::SystemDefault,
                &DeviceChoice::SystemDefault
            ),
            Some(DeviceChoice::SystemDefault)
        );
    }

    #[test]
    fn a_device_missing_before_the_change_falls_back_without_a_notice() {
        let (before, _) = headset_lists();
        let stale = DeviceChoice::Device("55".into());
        assert_eq!(disconnect_notice(&before, &stale, before.first()), None);
    }

    #[test]
    fn the_adm_always_gets_an_input_index_at_call_start() {
        // The ADM keeps the last selected index across calls, so the call start selects one
        // for the system default too.
        let devices = [
            device(0, "default (MacBook Pro Microphone)", "73"),
            device(1, "MacBook Pro Microphone", "73"),
            device(2, "USB Headset", "81"),
        ];
        assert_eq!(
            input_index(&devices, &DeviceChoice::Device("55".into()), None),
            Some(0)
        );
        assert_eq!(
            input_index(&devices, &DeviceChoice::SystemDefault, None),
            Some(0)
        );
        assert_eq!(
            input_index(&devices, &DeviceChoice::Device("81".into()), None),
            Some(2)
        );
    }

    #[test]
    fn an_unknown_device_refreshes_the_list_before_the_switch() {
        let devices = stale_mac_lists();
        assert!(unknown_device(&devices, &DeviceChoice::Device("55".into())));
        assert!(unknown_device(&[], &DeviceChoice::Device("81".into())));
        assert!(!unknown_device(
            &devices,
            &DeviceChoice::Device("81".into())
        ));
        assert!(!unknown_device(&devices, &DeviceChoice::SystemDefault));
    }

    #[test]
    fn a_missing_input_is_reported_once_per_change() {
        let devices = stale_mac_lists();
        let missing = DeviceChoice::Device("55".into());
        assert!(missing_input_reported(
            &devices,
            &DeviceChoice::SystemDefault,
            &missing
        ));
        assert!(!missing_input_reported(&devices, &missing, &missing));
        assert!(!missing_input_reported(
            &devices,
            &missing,
            &DeviceChoice::Device("81".into())
        ));
    }

    #[test]
    fn unnamed_devices_are_hidden() {
        let entries = menu_entries(&[device(0, "  ", "g")]);
        assert_eq!(entries.len(), 1);
    }
}
