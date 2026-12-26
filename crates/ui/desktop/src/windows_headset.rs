//! The telephony controls of a USB headset on Windows (HID usage page Telephony, usage Headset).
//! While a call runs, the headset's Phone Mute button toggles the call's mute, and the Off-Hook
//! and Mute LEDs show the call, for headsets that honour them. Only the headset that holds the
//! call's microphone is followed: the HID interface and the audio endpoint share a container id.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_DevNode_PropertyW,
    CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
    CM_Get_Device_Interface_PropertyW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetHidGuid,
    HidD_GetPreparsedData, HidD_SetOutputReport, HidP_GetCaps, HidP_GetSpecificButtonCaps,
    HidP_GetUsages, HidP_InitializeReportForID, HidP_Input, HidP_Output, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_InstanceId, DEVPROPTYPE,
};
use windows::Win32::Foundation::{
    CloseHandle, DEVPROPKEY, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE, NTSTATUS,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows::core::{GUID, PCWSTR};

const PAGE_TELEPHONY: u16 = 0x0B;
const USAGE_HEADSET: u16 = 0x05;
const USAGE_PHONE_MUTE: u16 = 0x2F;
const PAGE_LED: u16 = 0x08;
const LED_MUTE: u16 = 0x09;
const LED_OFF_HOOK: u16 = 0x17;
/// The SWD\MMDEVAPI device of an audio endpoint id like "{0.0.1.00000000}.{guid}".
const ENDPOINT_PREFIX: &str = "SWD\\MMDEVAPI\\";
const POLL: Duration = Duration::from_millis(100);
/// A second press this soon after the last is a bounce: the HiDock H1 once sent two presses
/// 128 ms apart right after the PC switched its Off-Hook LED on.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// How often to look again for a headset that is not (or no longer) connected.
const RESCAN: Duration = Duration::from_secs(3);

/// The newest watch. A watcher thread that is still winding down after its call ended must not
/// switch off the LEDs that the next call's watcher just set.
static LATEST: AtomicU64 = AtomicU64::new(0);

// The windows crate's binding takes the report as a shared slice, but the call writes into it.
#[link(name = "hid")]
unsafe extern "system" {
    #[link_name = "HidP_SetUsages"]
    fn hidp_set_usages(
        report_type: i32,
        usage_page: u16,
        link_collection: u16,
        usages: *mut u16,
        usage_count: *mut u32,
        preparsed: PHIDP_PREPARSED_DATA,
        report: *mut u8,
        report_length: u32,
    ) -> NTSTATUS;
}

/// Something the user did on the headset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadsetEvent {
    /// The Phone Mute button was pressed. It reports presses, not a state.
    MuteButton,
}

enum Command {
    Microphone(Option<String>),
    Muted(bool),
}

/// Stops the watcher and turns the headset's call LEDs off when dropped.
pub struct HeadsetWatch {
    id: u64,
    stop: Arc<AtomicBool>,
    commands: mpsc::Sender<Command>,
}

impl HeadsetWatch {
    /// Tells this watch's events apart from those of an earlier one that is still winding down.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The call's microphone changed: its endpoint id, or None for the system default.
    pub fn set_microphone(&self, endpoint: Option<String>) {
        let _ = self.commands.send(Command::Microphone(endpoint));
    }

    /// Shows the call's mute state on the headset's Mute LED.
    pub fn set_muted(&self, muted: bool) {
        let _ = self.commands.send(Command::Muted(muted));
    }
}

impl Drop for HeadsetWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Follows the headset that holds microphone `endpoint` (None: the system default) until the
/// watch is dropped. Nothing is sent while no such headset is connected.
pub fn watch(
    endpoint: Option<String>,
    muted: bool,
) -> (HeadsetWatch, UnboundedReceiver<HeadsetEvent>) {
    let (sender, receiver) = unbounded_channel();
    let (commands, inbox) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let id = LATEST.fetch_add(1, Ordering::Relaxed) + 1;
    let spawned = std::thread::Builder::new()
        .name("headset-watch".into())
        .spawn(move || {
            let headset = follow(&thread_stop, &sender, &inbox, endpoint, muted);
            if let Some(headset) = headset
                && LATEST.load(Ordering::Relaxed) == id
            {
                headset.set_leds(false, false);
            }
        });
    if let Err(error) = spawned {
        log::warn!("the call does not follow the headset buttons: {error}");
    }
    (HeadsetWatch { id, stop, commands }, receiver)
}

fn follow(
    stop: &AtomicBool,
    sender: &UnboundedSender<HeadsetEvent>,
    inbox: &mpsc::Receiver<Command>,
    mut endpoint: Option<String>,
    mut muted: bool,
) -> Option<Headset> {
    let mut headset: Option<Headset> = None;
    // The endpoint the headset was found for: the system default can change during a call.
    let mut followed: Option<String> = None;
    let mut next_scan = Instant::now();
    while !stop.load(Ordering::Relaxed) && !sender.is_closed() {
        let mut leds_changed = false;
        while let Ok(command) = inbox.try_recv() {
            match command {
                Command::Microphone(next) if next != endpoint => {
                    endpoint = next;
                    if let Some(old) = headset.take() {
                        old.set_leds(false, false);
                    }
                    next_scan = Instant::now();
                }
                Command::Microphone(_) => {}
                Command::Muted(next) => {
                    leds_changed |= next != muted;
                    muted = next;
                }
            }
        }
        if headset.is_some() && endpoint.is_none() && Instant::now() >= next_scan {
            next_scan = Instant::now() + RESCAN;
            if system_default_microphone() != followed
                && let Some(old) = headset.take()
            {
                old.set_leds(false, false);
                next_scan = Instant::now();
            }
        }
        if headset.is_none() && Instant::now() >= next_scan {
            next_scan = Instant::now() + RESCAN;
            followed = endpoint.clone().or_else(system_default_microphone);
            headset = followed.as_deref().and_then(find_headset);
            if let Some(found) = &headset {
                log::info!("calls: following the headset buttons of the call microphone");
                found.set_leds(true, muted);
            }
        }
        let Some(current) = headset.as_mut() else {
            std::thread::sleep(POLL);
            continue;
        };
        if leds_changed {
            current.set_leds(true, muted);
        }
        match current.poll(POLL) {
            Ok(true) => {
                if sender.send(HeadsetEvent::MuteButton).is_err() {
                    break;
                }
            }
            Ok(false) => {}
            // Unplugged or gone to sleep: look for it again.
            Err(()) => headset = None,
        }
    }
    headset
}

/// True once per press: the button's usage appears in a report after a report without it, and
/// not within `DEBOUNCE` of the last press.
fn mute_pressed(button: &mut Button, down: bool, now: Instant) -> bool {
    let pressed = down && !button.down;
    button.down = down;
    if !pressed || button.last_press.is_some_and(|last| now - last < DEBOUNCE) {
        return false;
    }
    button.last_press = Some(now);
    true
}

#[derive(Default)]
struct Button {
    down: bool,
    last_press: Option<Instant>,
}

struct Headset {
    handle: HANDLE,
    /// A second, synchronous handle for LED reports: a write must not share the overlapped
    /// handle while its read is pending.
    write_handle: Option<HANDLE>,
    event: HANDLE,
    preparsed: PHIDP_PREPARSED_DATA,
    /// Heap allocations, so the kernel's pointers into them stay valid while a read is pending.
    buffer: Vec<u8>,
    overlapped: Box<OVERLAPPED>,
    pending: bool,
    output_len: usize,
    /// Each LED the headset has, with the output report that carries it.
    leds: Vec<(u16, u8)>,
    mute: Button,
}

// The handles and the preparsed data are only used from the watcher thread.
unsafe impl Send for Headset {}

impl Headset {
    fn open(path: &[u16]) -> Option<Headset> {
        unsafe {
            let handle = CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
            .ok()?;
            let mut preparsed = PHIDP_PREPARSED_DATA::default();
            if !HidD_GetPreparsedData(handle, &mut preparsed) {
                let _ = CloseHandle(handle);
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            let telephony = HidP_GetCaps(preparsed, &mut caps) == HIDP_STATUS_SUCCESS
                && caps.UsagePage == PAGE_TELEPHONY
                && caps.Usage == USAGE_HEADSET
                && caps.InputReportByteLength > 0;
            let event = if telephony {
                CreateEventW(None, true, false, PCWSTR::null()).ok()
            } else {
                None
            };
            let Some(event) = event else {
                HidD_FreePreparsedData(preparsed);
                let _ = CloseHandle(handle);
                return None;
            };
            let leds = [LED_OFF_HOOK, LED_MUTE].into_iter().filter_map(|usage| {
                let mut button = [HIDP_BUTTON_CAPS::default()];
                let mut count = 1u16;
                (HidP_GetSpecificButtonCaps(
                    HidP_Output,
                    Some(PAGE_LED),
                    None,
                    Some(usage),
                    button.as_mut_ptr(),
                    &mut count,
                    preparsed,
                ) == HIDP_STATUS_SUCCESS
                    && count > 0)
                    .then_some((usage, button[0].ReportID))
            });
            let leds: Vec<(u16, u8)> = leds.collect();
            Some(Headset {
                handle,
                event,
                preparsed,
                buffer: vec![0; usize::from(caps.InputReportByteLength)],
                overlapped: Box::new(OVERLAPPED {
                    hEvent: event,
                    ..Default::default()
                }),
                pending: false,
                output_len: usize::from(caps.OutputReportByteLength),
                leds,
                write_handle: CreateFileW(
                    PCWSTR(path.as_ptr()),
                    GENERIC_WRITE.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
                .ok(),
                mute: Button::default(),
            })
        }
    }

    /// Waits up to `timeout` for an input report. Ok(true) when it carries a new press of mute.
    fn poll(&mut self, timeout: Duration) -> Result<bool, ()> {
        unsafe {
            if !self.pending {
                ResetEvent(self.event).map_err(|_| ())?;
                match ReadFile(
                    self.handle,
                    Some(&mut self.buffer),
                    None,
                    Some(&mut *self.overlapped),
                ) {
                    Ok(()) => {}
                    Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {}
                    Err(_) => return Err(()),
                }
                self.pending = true;
            }
            match WaitForSingleObject(self.event, timeout.as_millis() as u32) {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => return Ok(false),
                _ => return Err(()),
            }
            self.pending = false;
            let mut read = 0u32;
            GetOverlappedResult(self.handle, &*self.overlapped, &mut read, false)
                .map_err(|_| ())?;
            let down = self.reports_mute();
            Ok(mute_pressed(&mut self.mute, down, Instant::now()))
        }
    }

    fn reports_mute(&mut self) -> bool {
        let mut usages = [0u16; 32];
        let mut count = usages.len() as u32;
        let status = unsafe {
            HidP_GetUsages(
                HidP_Input,
                PAGE_TELEPHONY,
                None,
                usages.as_mut_ptr(),
                &mut count,
                self.preparsed,
                &mut self.buffer,
            )
        };
        status == HIDP_STATUS_SUCCESS && usages[..count as usize].contains(&USAGE_PHONE_MUTE)
    }

    /// Best effort: some headsets keep their own mute light and ignore these LEDs.
    fn set_leds(&self, in_call: bool, muted: bool) {
        let Some(write_handle) = self.write_handle.filter(|_| self.output_len > 0) else {
            return;
        };
        let mut reports: Vec<u8> = self.leds.iter().map(|(_, report)| *report).collect();
        reports.sort_unstable();
        reports.dedup();
        for report_id in reports {
            let mut report = vec![0u8; self.output_len];
            unsafe {
                if HidP_InitializeReportForID(HidP_Output, report_id, self.preparsed, &mut report)
                    != HIDP_STATUS_SUCCESS
                {
                    continue;
                }
                for (usage, _) in self
                    .leds
                    .iter()
                    .filter(|(usage, report)| *report == report_id && lit(*usage, in_call, muted))
                {
                    let mut usage = *usage;
                    let mut count = 1u32;
                    let status = hidp_set_usages(
                        HidP_Output.0,
                        PAGE_LED,
                        0,
                        &mut usage,
                        &mut count,
                        self.preparsed,
                        report.as_mut_ptr(),
                        report.len() as u32,
                    );
                    if status != HIDP_STATUS_SUCCESS {
                        log::debug!("headset LED {usage:#x}: HidP_SetUsages {:#x}", status.0);
                    }
                }
                if !HidD_SetOutputReport(write_handle, report.as_ptr().cast(), report.len() as u32)
                {
                    log::debug!("headset LED report {report_id} was not accepted");
                }
            }
        }
    }
}

/// Off-Hook shows a call, Mute a muted one.
fn lit(usage: u16, in_call: bool, muted: bool) -> bool {
    match usage {
        LED_OFF_HOOK => in_call,
        LED_MUTE => in_call && muted,
        _ => false,
    }
}

impl Drop for Headset {
    fn drop(&mut self) {
        unsafe {
            if self.pending {
                let _ = CancelIoEx(self.handle, Some(&*self.overlapped));
                let mut read = 0u32;
                let _ = GetOverlappedResult(self.handle, &*self.overlapped, &mut read, true);
            }
            HidD_FreePreparsedData(self.preparsed);
            let _ = CloseHandle(self.handle);
            if let Some(write_handle) = self.write_handle {
                let _ = CloseHandle(write_handle);
            }
            let _ = CloseHandle(self.event);
        }
    }
}

fn system_default_microphone() -> Option<String> {
    calling::devices::system_default_id(calling::devices::Flow::Capture)
}

/// The telephony headset in the same container as the microphone with this endpoint id.
fn find_headset(endpoint: &str) -> Option<Headset> {
    let container = device_container(&wide(&format!("{ENDPOINT_PREFIX}{endpoint}")))?;
    hid_interfaces()
        .into_iter()
        .filter(|path| interface_container(path) == Some(container))
        .find_map(|path| Headset::open(&path))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Every present HID interface path, each NUL-terminated.
fn hid_interfaces() -> Vec<Vec<u16>> {
    unsafe {
        let guid = HidD_GetHidGuid();
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(
            &mut len,
            &guid,
            PCWSTR::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) != CR_SUCCESS
        {
            return Vec::new();
        }
        let mut list = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(
            &guid,
            PCWSTR::null(),
            &mut list,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        ) != CR_SUCCESS
        {
            return Vec::new();
        }
        split_multi_sz(&list)
    }
}

fn split_multi_sz(list: &[u16]) -> Vec<Vec<u16>> {
    list.split(|unit| *unit == 0)
        .filter(|path| !path.is_empty())
        .map(|path| path.iter().copied().chain(std::iter::once(0)).collect())
        .collect()
}

fn interface_container(path: &[u16]) -> Option<GUID> {
    let mut instance = [0u16; 512];
    let mut size = std::mem::size_of_val(&instance) as u32;
    let mut kind = DEVPROPTYPE::default();
    let found = unsafe {
        CM_Get_Device_Interface_PropertyW(
            PCWSTR(path.as_ptr()),
            &DEVPKEY_Device_InstanceId,
            &mut kind,
            Some(instance.as_mut_ptr().cast()),
            &mut size,
            0,
        )
    };
    (found == CR_SUCCESS).then_some(())?;
    device_container(&instance)
}

/// The container id of a device instance id (NUL-terminated).
fn device_container(instance: &[u16]) -> Option<GUID> {
    unsafe {
        let mut node = 0u32;
        if CM_Locate_DevNodeW(
            &mut node,
            PCWSTR(instance.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        ) != CR_SUCCESS
        {
            return None;
        }
        guid_property(node, &DEVPKEY_Device_ContainerId)
    }
}

unsafe fn guid_property(node: u32, key: &DEVPROPKEY) -> Option<GUID> {
    let mut guid = GUID::zeroed();
    let mut size = std::mem::size_of::<GUID>() as u32;
    let mut kind = DEVPROPTYPE::default();
    let found = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            key,
            &mut kind,
            Some((&mut guid as *mut GUID).cast()),
            &mut size,
            0,
        )
    };
    (found == CR_SUCCESS).then_some(guid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_press_toggles_once_until_the_button_is_released() {
        let mut button = Button::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // The HiDock H1 sends the press and then a report without it.
        assert!(mute_pressed(&mut button, true, at(0)));
        assert!(!mute_pressed(&mut button, true, at(10)));
        assert!(!mute_pressed(&mut button, false, at(65)));
        // A bounce 128 ms after the press.
        assert!(!mute_pressed(&mut button, true, at(128)));
        assert!(!mute_pressed(&mut button, false, at(190)));
        // The next real press, a second later.
        assert!(mute_pressed(&mut button, true, at(1100)));
        // A report for another control while the button is up.
        assert!(!mute_pressed(&mut button, false, at(1160)));
        assert!(mute_pressed(&mut button, true, at(2000)));
    }

    #[test]
    fn only_a_call_lights_the_leds_and_only_a_muted_one_the_mute_led() {
        assert!(lit(LED_OFF_HOOK, true, false));
        assert!(!lit(LED_MUTE, true, false));
        assert!(lit(LED_MUTE, true, true));
        assert!(!lit(LED_OFF_HOOK, false, true));
        assert!(!lit(LED_MUTE, false, true));
    }

    /// Needs a USB headset with telephony controls behind the default microphone. Opens it,
    /// writes nothing: `cargo t windows_headset -- --ignored`.
    #[test]
    #[ignore]
    fn the_default_microphone_has_a_headset_live() {
        let microphone = system_default_microphone().expect("no default microphone");
        let headset = find_headset(&microphone).expect("no telephony headset behind it");
        println!("leds: {:?}", headset.leds);
    }

    #[test]
    fn interface_lists_split_into_terminated_paths() {
        let list = wide("ab\0c\0");
        let paths = split_multi_sz(&list);
        assert_eq!(paths, vec![wide("ab"), wide("c")]);
    }
}
