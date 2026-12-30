//! The app a window belongs to: many windows look alike in the share menu without its icon and
//! name.
use crate::video_frame::VideoPicture;

const ICON_SIZE: u32 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareApp {
    pub name: String,
    pub icon: Option<VideoPicture>,
}

/// The apps of these windows, by window. A window whose app is not known is left out.
pub(crate) fn share_apps(windows: &[u64]) -> Vec<(u64, ShareApp)> {
    platform::apps_of(windows)
}

/// The icon nearest to the drawn size among those a window offers.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn nearest_icon(icons: Vec<VideoPicture>) -> Option<VideoPicture> {
    icons
        .into_iter()
        .min_by_key(|icon| (icon.width < ICON_SIZE, icon.width.abs_diff(ICON_SIZE)))
}

/// `_NET_WM_ICON`: width, height and then one ARGB number per pixel, for each size in turn.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn icons_of_property(numbers: &[u32]) -> Vec<VideoPicture> {
    const LARGEST: u32 = 1024;
    let mut icons = Vec::new();
    let mut rest = numbers;
    while let [width, height, pixels @ ..] = rest {
        if !(1..=LARGEST).contains(width) || !(1..=LARGEST).contains(height) {
            break;
        }
        let Some((pixels, next)) = pixels.split_at_checked((width * height) as usize) else {
            break;
        };
        icons.push(VideoPicture {
            width: *width,
            height: *height,
            bgra: pixels.iter().flat_map(|argb| argb.to_le_bytes()).collect(),
        });
        rest = next;
    }
    icons
}

#[cfg(target_os = "linux")]
mod platform {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    use x11rb::rust_connection::RustConnection;

    use super::{ShareApp, icons_of_property, nearest_icon};

    /// 4 MB of icons, more than any app sets.
    const ICON_NUMBERS: u32 = 1 << 20;

    pub(super) fn apps_of(windows: &[u64]) -> Vec<(u64, ShareApp)> {
        let Ok((connection, _)) = x11rb::connect(None) else {
            return Vec::new();
        };
        let icon_atom = connection
            .intern_atom(false, b"_NET_WM_ICON")
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|reply| reply.atom);
        // The capturer lists the frame a window manager puts around the app's own window.
        windows
            .iter()
            .filter_map(|window| {
                let own = app_window(&connection, u32::try_from(*window).ok()?, 0)?;
                let name = class_name(&connection, own)?;
                let icon = icon_atom.and_then(|atom| {
                    let property = connection
                        .get_property(false, own, atom, AtomEnum::CARDINAL, 0, ICON_NUMBERS)
                        .ok()?
                        .reply()
                        .ok()?;
                    let numbers: Vec<u32> = property.value32()?.collect();
                    nearest_icon(icons_of_property(&numbers))
                });
                Some((*window, ShareApp { name, icon }))
            })
            .collect()
    }

    fn app_window(connection: &RustConnection, window: u32, depth: u32) -> Option<u32> {
        const DEEPEST: u32 = 3;
        if class_name(connection, window).is_some() {
            return Some(window);
        }
        if depth == DEEPEST {
            return None;
        }
        let children = connection.query_tree(window).ok()?.reply().ok()?.children;
        children
            .into_iter()
            .find_map(|child| app_window(connection, child, depth + 1))
    }

    /// `WM_CLASS` is the name of the instance and of the app, each ending in a zero byte.
    fn class_name(connection: &RustConnection, window: u32) -> Option<String> {
        let property = connection
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
            .ok()?
            .reply()
            .ok()?;
        super::app_name_of_class(&property.value)
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn app_name_of_class(class: &[u8]) -> Option<String> {
    let mut parts = class
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty());
    let instance = parts.next()?;
    let name = String::from_utf8_lossy(parts.next().unwrap_or(instance));
    let mut letters = name.trim().chars();
    let first = letters.next()?;
    Some(first.to_uppercase().chain(letters).collect())
}

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::ffi::c_void;

    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HBITMAP, ReleaseDC,
    };
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::Shell::ExtractIconExW;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, FindWindowExW, GCLP_HICON, GetClassLongPtrW, GetIconInfo,
        GetWindowThreadProcessId, HICON, ICON_BIG, ICONINFO, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
        WM_GETICON,
    };
    use windows::core::{HSTRING, PCWSTR, PWSTR, w};

    use super::ShareApp;
    use crate::video_frame::VideoPicture;

    /// Store apps draw inside a window of this program.
    const STORE_APP_HOST: &str = "applicationframehost.exe";
    const ICON_WAIT_MS: u32 = 100;

    pub(super) fn apps_of(windows: &[u64]) -> Vec<(u64, ShareApp)> {
        let mut names: HashMap<String, String> = HashMap::new();
        windows
            .iter()
            .filter_map(|window| {
                let handle = HWND(*window as usize as *mut c_void);
                let path = program_of(handle)?;
                let name = names
                    .entry(path.clone())
                    .or_insert_with(|| description(&path).unwrap_or_else(|| file_stem(&path)))
                    .clone();
                let icon = window_icon(handle).or_else(|| program_icon(&path));
                Some((*window, ShareApp { name, icon }))
            })
            .collect()
    }

    fn program_of(window: HWND) -> Option<String> {
        let path = process_path(window)?;
        if !path.to_lowercase().ends_with(STORE_APP_HOST) {
            return Some(path);
        }
        // SAFETY: a window that is gone by now gives an error.
        let content =
            unsafe { FindWindowExW(Some(window), None, w!("Windows.UI.Core.CoreWindow"), None) };
        content
            .ok()
            .filter(|content| !content.is_invalid())
            .and_then(process_path)
            .or(Some(path))
    }

    fn process_path(window: HWND) -> Option<String> {
        let mut process_id = 0;
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        // SAFETY: `path` holds `length` characters and the handle is closed below.
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut process_id));
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
            let read = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut length,
            );
            let _ = CloseHandle(process);
            read.ok()?;
        }
        Some(String::from_utf16_lossy(&path[..length as usize]))
    }

    fn file_stem(path: &str) -> String {
        std::path::Path::new(path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The name Task Manager shows for a program.
    fn description(path: &str) -> Option<String> {
        let path = HSTRING::from(path);
        // SAFETY: the version block outlives every pointer into it.
        unsafe {
            let size = GetFileVersionInfoSizeW(&path, None);
            if size == 0 {
                return None;
            }
            let mut block = vec![0u8; size as usize];
            GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()).ok()?;
            let value = |key: &str| {
                let mut data: *mut c_void = std::ptr::null_mut();
                let mut length = 0u32;
                let found = VerQueryValueW(
                    block.as_ptr().cast(),
                    &HSTRING::from(key),
                    &mut data,
                    &mut length,
                );
                (found.as_bool() && !data.is_null() && length > 0).then_some((data, length))
            };
            let (translation, length) = value("\\VarFileInfo\\Translation")?;
            if length < 4 {
                return None;
            }
            let [language, code_page] = translation.cast::<[u16; 2]>().read_unaligned();
            let key = format!("\\StringFileInfo\\{language:04x}{code_page:04x}\\FileDescription");
            let (text, _) = value(&key)?;
            let text = PCWSTR(text.cast()).to_string().ok()?;
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
    }

    fn window_icon(window: HWND) -> Option<VideoPicture> {
        let mut answer = 0usize;
        // SAFETY: the icon belongs to the window or its class and is only read.
        unsafe {
            SendMessageTimeoutW(
                window,
                WM_GETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                ICON_WAIT_MS,
                Some(&mut answer),
            );
            let handle = if answer == 0 {
                GetClassLongPtrW(window, GCLP_HICON)
            } else {
                answer
            };
            picture_of(HICON(handle as *mut c_void))
        }
    }

    fn program_icon(path: &str) -> Option<VideoPicture> {
        let mut icon = HICON::default();
        // SAFETY: the icon is ours and destroyed after reading.
        unsafe {
            ExtractIconExW(&HSTRING::from(path), 0, Some(&mut icon), None, 1);
            let picture = picture_of(icon);
            if !icon.is_invalid() {
                let _ = DestroyIcon(icon);
            }
            picture
        }
    }

    /// # Safety
    /// `icon` is empty or an icon of this session.
    unsafe fn picture_of(icon: HICON) -> Option<VideoPicture> {
        if icon.is_invalid() {
            return None;
        }
        let mut info = ICONINFO::default();
        unsafe {
            GetIconInfo(icon, &mut info).ok()?;
            let picture = bitmap_pixels(info.hbmColor);
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            // An icon without an alpha channel would be invisible.
            picture.filter(|picture| picture.bgra.chunks_exact(4).any(|pixel| pixel[3] != 0))
        }
    }

    unsafe fn bitmap_pixels(bitmap: HBITMAP) -> Option<VideoPicture> {
        if bitmap.is_invalid() {
            return None;
        }
        let mut shape = BITMAP::default();
        unsafe {
            GetObjectW(
                bitmap.into(),
                size_of::<BITMAP>() as i32,
                Some((&raw mut shape).cast()),
            );
            let (width, height) = (shape.bmWidth, shape.bmHeight);
            if !(1..=256).contains(&width) || !(1..=256).contains(&height) {
                return None;
            }
            let mut bgra = vec![0u8; (width * height * 4) as usize];
            let mut format = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let screen = GetDC(None);
            let lines = GetDIBits(
                screen,
                bitmap,
                0,
                height as u32,
                Some(bgra.as_mut_ptr().cast()),
                &mut format,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, screen);
            (lines == height).then_some(VideoPicture {
                width: width as u32,
                height: height as u32,
                bgra,
            })
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    pub(super) fn apps_of(_windows: &[u64]) -> Vec<(u64, super::ShareApp)> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{app_name_of_class, icons_of_property, nearest_icon};

    #[test]
    fn the_app_name_comes_from_the_window_class() {
        let name = |class: &[u8]| app_name_of_class(class);
        assert_eq!(name(b"navigator\0firefox\0").as_deref(), Some("Firefox"));
        assert_eq!(name(b"xterm\0").as_deref(), Some("Xterm"));
        assert_eq!(name(b"\0"), None);
    }

    #[test]
    fn the_icon_nearest_to_the_drawn_size_is_taken() {
        let mut property = Vec::new();
        for size in [16u32, 48, 256] {
            property.extend([size, size]);
            property.extend(std::iter::repeat_n(0xFF11_2233, (size * size) as usize));
        }
        let icons = icons_of_property(&property);
        assert_eq!(icons.len(), 3);
        assert_eq!(icons[0].bgra[..4], [0x33, 0x22, 0x11, 0xFF]);
        assert_eq!(nearest_icon(icons).unwrap().width, 48);
        assert!(icons_of_property(&[64, 64, 1, 2]).is_empty(), "cut off");
        assert!(icons_of_property(&[0, 0]).is_empty());
    }
}
