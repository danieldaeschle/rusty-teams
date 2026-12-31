use std::ffi::c_void;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use calling::ShareKind;
use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CLOAKED, DWMWA_COLOR_NONE, DWMWA_EXTENDED_FRAME_BOUNDS,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, DEVMODEW, DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICEW, DeleteObject,
    ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromRect, MonitorFromWindow,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Shell::{
    ITaskbarList3, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_QUIET_TIME,
    QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO,
    FlashWindowEx, GW_HWNDPREV, GWL_EXSTYLE, GWL_STYLE, GetWindow, GetWindowLongPtrW,
    GetWindowRect, HICON, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, ICONINFO, IsIconic,
    IsWindowVisible, LWA_ALPHA, SM_CXSMICON, SPI_GETCLIENTAREAANIMATION, SW_HIDE, SW_RESTORE,
    SW_SHOW, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, SystemParametersInfoW, WDA_EXCLUDEFROMCAPTURE, WM_SETICON,
    WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    WS_THICKFRAME,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

use super::stack_plan::{StackPlan, stack_plan};
use super::{NativeHandle, ScreenRect, ShareGeometry, WorkArea};
use crate::notify::badge::{Badge, render_badge};
use crate::notify::second_ringer::SecondRinger;

const WINDOW_ICON_SIZE: f32 = 32.;
const WINDOW_SMALL_ICON_SIZE: f32 = 16.;
const BASE_DPI: f32 = 96.;
const RING_POLL: Duration = Duration::from_millis(20);

fn hwnd(handle: NativeHandle) -> HWND {
    HWND(handle as *mut c_void)
}

pub fn native_handle(window: &Window) -> Option<NativeHandle> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

pub fn window_transparency_available(_window: &Window) -> bool {
    // GPUI then renders into an opaque hwnd swap chain without alpha.
    !std::env::var("GPUI_DISABLE_DIRECT_COMPOSITION")
        .is_ok_and(|value| value == "true" || value == "1")
}

pub fn prepare_toast_window(handle: NativeHandle) {
    unsafe {
        // GPUI creates popups with style 0, and Windows adds a caption frame to that on its own.
        let frame = (WS_CAPTION | WS_THICKFRAME).0 as isize;
        let style = GetWindowLongPtrW(hwnd(handle), GWL_STYLE);
        SetWindowLongPtrW(
            hwnd(handle),
            GWL_STYLE,
            (style & !frame) | WS_POPUP.0 as isize,
        );
        let _ = SetWindowPos(
            hwnd(handle),
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let style = GetWindowLongPtrW(hwnd(handle), GWL_EXSTYLE);
        SetWindowLongPtrW(
            hwnd(handle),
            GWL_EXSTYLE,
            style | WS_EX_NOACTIVATE.0 as isize,
        );
        let no_border = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd(handle),
            DWMWA_BORDER_COLOR,
            &no_border as *const _ as *const c_void,
            size_of::<u32>() as u32,
        );
        let preference = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd(handle),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const _ as *const c_void,
            size_of_val(&preference) as u32,
        );
    }
}

pub fn set_activatable(handle: NativeHandle, activatable: bool) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd(handle), GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        let updated = if activatable {
            style & !flag
        } else {
            style | flag
        };
        SetWindowLongPtrW(hwnd(handle), GWL_EXSTYLE, updated);
        if activatable {
            let _ = SetForegroundWindow(hwnd(handle));
        }
    }
}

pub fn work_area(handle: NativeHandle) -> Option<WorkArea> {
    unsafe {
        let monitor = MonitorFromWindow(hwnd(handle), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let RECT {
            left,
            top,
            right,
            bottom,
        } = info.rcWork;
        let dpi = GetDpiForWindow(hwnd(handle));
        Some(WorkArea {
            left,
            top,
            right,
            bottom,
            scale: if dpi == 0 { 1. } else { dpi as f32 / BASE_DPI },
        })
    }
}

pub fn work_area_at(x: i32, y: i32) -> Option<WorkArea> {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (0, 0);
        let scale = match GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) {
            Ok(()) if dpi_x > 0 => dpi_x as f32 / BASE_DPI,
            _ => 1.,
        };
        let RECT {
            left,
            top,
            right,
            bottom,
        } = info.rcWork;
        Some(WorkArea {
            left,
            top,
            right,
            bottom,
            scale,
        })
    }
}

pub fn place(handle: NativeHandle, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd(handle),
            Some(HWND_TOPMOST),
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

fn is_topmost(window: HWND) -> bool {
    unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as isize != 0 }
}

fn band_after(shared_topmost: bool, previous: Option<HWND>) -> HWND {
    match previous {
        Some(previous) if shared_topmost || !is_topmost(previous) => previous,
        _ if shared_topmost => HWND_TOPMOST,
        _ => HWND_NOTOPMOST,
    }
}

fn windows_above(shared: HWND, group: &[NativeHandle]) -> Vec<NativeHandle> {
    let mut above = Vec::new();
    let mut current = shared;
    while let Ok(previous) = unsafe { GetWindow(current, GW_HWNDPREV) } {
        above.push(previous.0 as NativeHandle);
        if !group.contains(&(previous.0 as NativeHandle)) {
            break;
        }
        current = previous;
    }
    above
}

pub fn place_rect(handle: NativeHandle, x: i32, y: i32, width: i32, height: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd(handle),
            None,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
        );
    }
}

pub fn stack_group_above(shared: NativeHandle, group: &[NativeHandle]) {
    let shared = hwnd(shared);
    let above = windows_above(shared, group);
    let StackPlan::Rebuild { after } = stack_plan(&above, group) else {
        return;
    };
    let mut insert_after = band_after(is_topmost(shared), after.map(hwnd));
    for handle in group {
        unsafe {
            let _ = SetWindowPos(
                hwnd(*handle),
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
        insert_after = hwnd(*handle);
    }
}

pub fn show_window_inactive(handle: NativeHandle) {
    unsafe {
        let _ = ShowWindow(hwnd(handle), SW_SHOWNOACTIVATE);
    }
}

pub fn exclude_from_capture(handle: NativeHandle) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd(handle), WDA_EXCLUDEFROMCAPTURE);
    }
}

pub fn make_window_click_through(window: &Window) {
    if let Some(handle) = native_handle(window) {
        make_click_through(handle);
    }
}

fn make_click_through(handle: NativeHandle) {
    unsafe {
        let style = GetWindowLongPtrW(hwnd(handle), GWL_EXSTYLE);
        let added = (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE).0 as isize;
        SetWindowLongPtrW(hwnd(handle), GWL_EXSTYLE, style | added);
        // A layered window stays invisible until its alpha is set.
        let _ = SetLayeredWindowAttributes(hwnd(handle), COLORREF(0), u8::MAX, LWA_ALPHA);
    }
}

pub fn window_minimized(handle: NativeHandle) -> bool {
    unsafe { IsIconic(hwnd(handle)).as_bool() }
}

fn screen_rect(rect: RECT) -> ScreenRect {
    ScreenRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

pub fn window_rect(handle: NativeHandle) -> Option<ScreenRect> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd(handle), &mut rect).ok()? };
    Some(screen_rect(rect))
}

fn visible_frame(window: HWND) -> Option<ScreenRect> {
    let mut rect = RECT::default();
    unsafe {
        if IsIconic(window).as_bool() || !IsWindowVisible(window).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        let queried = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            size_of::<u32>() as u32,
        );
        if queried.is_ok() && cloaked != 0 {
            return None;
        }
        // Excludes the invisible resize margin that GetWindowRect includes.
        let framed = DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut _ as *mut c_void,
            size_of::<RECT>() as u32,
        );
        if framed.is_err() {
            GetWindowRect(window, &mut rect).ok()?;
        }
    }
    Some(screen_rect(rect))
}

fn screen_frame(index: u32) -> Option<ScreenRect> {
    unsafe {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0).as_bool()
            || device.StateFlags & DISPLAY_DEVICE_ACTIVE == Default::default()
        {
            return None;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !EnumDisplaySettingsW(
            PCWSTR(device.DeviceName.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
        .as_bool()
        {
            return None;
        }
        let position = mode.Anonymous1.Anonymous2.dmPosition;
        Some(ScreenRect {
            left: position.x,
            top: position.y,
            right: position.x + mode.dmPelsWidth as i32,
            bottom: position.y + mode.dmPelsHeight as i32,
        })
    }
}

fn geometry_around(target: ScreenRect) -> Option<ShareGeometry> {
    unsafe {
        let rect = RECT {
            left: target.left,
            top: target.top,
            right: target.right,
            bottom: target.bottom,
        };
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (0, 0);
        let scale = match GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) {
            Ok(()) if dpi_x > 0 => dpi_x as f32 / BASE_DPI,
            _ => 1.,
        };
        let RECT {
            left,
            top,
            right,
            bottom,
        } = info.rcWork;
        Some(ShareGeometry {
            target,
            work: WorkArea {
                left,
                top,
                right,
                bottom,
                scale,
            },
        })
    }
}

pub fn share_geometry(kind: ShareKind, id: u64) -> Option<ShareGeometry> {
    let target = match kind {
        ShareKind::Screen => screen_frame(u32::try_from(id).ok()?)?,
        ShareKind::Window => visible_frame(hwnd(id as NativeHandle))?,
        ShareKind::Camera => return None,
    };
    geometry_around(target)
}

pub fn system_quiet() -> bool {
    let state = unsafe { SHQueryUserNotificationState() };
    matches!(
        state,
        Ok(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE | QUNS_QUIET_TIME)
    )
}

pub fn restore_and_raise(handle: NativeHandle) {
    unsafe {
        let command = if IsIconic(hwnd(handle)).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(hwnd(handle), command);
        let _ = SetForegroundWindow(hwnd(handle));
    }
}

pub fn hide_window(handle: NativeHandle) {
    unsafe {
        let _ = ShowWindow(hwnd(handle), SW_HIDE);
    }
}

pub fn flash(handle: NativeHandle) {
    let info = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: hwnd(handle),
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

pub fn stop_flash(handle: NativeHandle) {
    let info = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: hwnd(handle),
        dwFlags: FLASHW_STOP,
        uCount: 0,
        dwTimeout: 0,
    };
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

pub fn set_badge(handle: NativeHandle, badge: Option<&Badge>) {
    unsafe {
        let Ok(taskbar) =
            CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        else {
            return;
        };
        if taskbar.HrInit().is_err() {
            return;
        }
        match badge {
            None => {
                let _ = taskbar.SetOverlayIcon(hwnd(handle), HICON::default(), w!(""));
            }
            Some(badge) => {
                let Some(icon) = icon_from_badge(badge, handle) else {
                    return;
                };
                let description =
                    HSTRING::from(app_base::ui_locale::tr("base.taskbar.unread_chats"));
                let _ = taskbar.SetOverlayIcon(hwnd(handle), icon, &description);
                let _ = DestroyIcon(icon);
            }
        }
    }
}

unsafe fn icon_from_badge(badge: &Badge, handle: NativeHandle) -> Option<HICON> {
    unsafe {
        let dpi = GetDpiForWindow(hwnd(handle));
        let size = GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16) as u32;
        icon_from_bgra(&render_badge(badge, size), size)
    }
}

unsafe fn icon_from_bgra(pixels: &[u8], size: u32) -> Option<HICON> {
    unsafe {
        let color = CreateBitmap(
            size as i32,
            size as i32,
            1,
            32,
            Some(pixels.as_ptr() as *const c_void),
        );
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

pub fn set_window_icon(window: &Window, png: &[u8]) {
    let Some(handle) = native_handle(window) else {
        return;
    };
    let Ok(decoded) = image::load_from_memory(png) else {
        return;
    };
    let dpi = unsafe { GetDpiForWindow(hwnd(handle)) };
    let scale = if dpi == 0 { 1. } else { dpi as f32 / BASE_DPI };
    for (kind, base_size) in [
        (ICON_BIG, WINDOW_ICON_SIZE),
        (ICON_SMALL, WINDOW_SMALL_ICON_SIZE),
    ] {
        let size = (base_size * scale).round() as u32;
        let mut pixels = decoded
            .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
            .to_rgba8()
            .into_raw();
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        unsafe {
            let Some(icon) = icon_from_bgra(&pixels, size) else {
                continue;
            };
            let previous = SendMessageW(
                hwnd(handle),
                WM_SETICON,
                Some(WPARAM(kind as usize)),
                Some(LPARAM(icon.0 as isize)),
            );
            if previous.0 != 0 {
                let _ = DestroyIcon(HICON(previous.0 as *mut c_void));
            }
        }
    }
}

static SOUND_OUTPUT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_sound_output(device_key: Option<String>) {
    *SOUND_OUTPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = device_key;
}

fn selected_output() -> Option<rodio::cpal::Device> {
    let device_key = SOUND_OUTPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()?;
    find_output(&device_key)
}

fn find_output(device_key: &str) -> Option<rodio::cpal::Device> {
    output_devices().find(|device| {
        let SecondRinger { id, name } = identity(device);
        id == device_key || name == device_key
    })
}

fn output_devices() -> impl Iterator<Item = rodio::cpal::Device> {
    use rodio::cpal::traits::HostTrait;
    rodio::cpal::default_host()
        .output_devices()
        .ok()
        .into_iter()
        .flatten()
}

fn identity(device: &rodio::cpal::Device) -> SecondRinger {
    use rodio::cpal::traits::DeviceTrait;
    SecondRinger {
        id: device.id().map(|id| id.1).unwrap_or_default(),
        name: device
            .description()
            .map(|description| full_name(&description))
            .unwrap_or_default(),
    }
}

/// cpal names a device "Speakers" and adds the name Windows shows, "Speakers (Realtek)".
fn full_name(description: &rodio::cpal::DeviceDescription) -> String {
    let shown_name = description.extended().first();
    shown_name.map_or_else(|| description.name().to_owned(), String::clone)
}

fn open_device_sink(device: rodio::cpal::Device) -> Option<rodio::MixerDeviceSink> {
    rodio::DeviceSinkBuilder::from_device(device)
        .and_then(|builder| builder.open_stream())
        .ok()
}

fn open_sound_sink() -> Option<rodio::MixerDeviceSink> {
    selected_output()
        .and_then(open_device_sink)
        .or_else(|| rodio::DeviceSinkBuilder::open_default_sink().ok())
}

pub(crate) fn open_speaker(
    recording: &crate::voice_player::Recording,
) -> Result<Box<dyn crate::voice_player::Speaker>, String> {
    let sink = open_sound_sink().ok_or("no sound output")?;
    Ok(Box::new(crate::voice_player::RodioSpeaker::new(
        sink, recording,
    )))
}

pub fn play_mp3_until(bytes: Vec<u8>, looped: bool, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        if let Some(sink) = open_sound_sink() {
            play_until(sink, bytes, looped, &stop);
        }
    });
}

/// Rings on a second device too. Nothing plays when the call tones already use that device,
/// or when it is not connected.
pub fn play_second_ring(bytes: Vec<u8>, ringer: SecondRinger, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let sink = ringer
            .find_in(output_devices(), identity)
            .filter(|device| !plays_call_tones(device))
            .and_then(open_device_sink);
        if let Some(sink) = sink {
            play_until(sink, bytes, true, &stop);
        }
    });
}

/// The id Windows gives an output stays the same while the device comes and goes.
pub fn stable_output_id(key: &str) -> String {
    key.to_owned()
}

fn plays_call_tones(device: &rodio::cpal::Device) -> bool {
    use rodio::cpal::traits::HostTrait;
    let output = selected_output().or_else(|| rodio::cpal::default_host().default_output_device());
    output.is_some_and(|output| identity(&output).id == identity(device).id)
}

fn play_until(mut sink: rodio::MixerDeviceSink, bytes: Vec<u8>, looped: bool, stop: &AtomicBool) {
    sink.log_on_drop(false);
    loop {
        let Ok(player) = rodio::play(sink.mixer(), Cursor::new(bytes.clone())) else {
            return;
        };
        while !player.empty() {
            if stop.load(Ordering::SeqCst) {
                player.stop();
                return;
            }
            std::thread::sleep(RING_POLL);
        }
        if !looped || stop.load(Ordering::SeqCst) {
            return;
        }
    }
}

pub fn play_mp3(bytes: Vec<u8>) {
    std::thread::spawn(move || {
        let Some(mut sink) = open_sound_sink() else {
            return;
        };
        sink.log_on_drop(false);
        if let Ok(player) = rodio::play(sink.mixer(), Cursor::new(bytes)) {
            player.sleep_until_end();
        }
    });
}

pub fn animations_enabled() -> bool {
    let mut enabled = BOOL(1);
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut BOOL as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || enabled.as_bool()
}
