//! Text values below the current user in the Windows registry.

use std::io;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW,
    RegSetKeyValueW,
};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::HSTRING;

fn outcome(status: WIN32_ERROR) -> io::Result<()> {
    status
        .ok()
        .map_err(|error| io::Error::other(error.message()))
}

fn removed(status: WIN32_ERROR) -> io::Result<()> {
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    outcome(status)
}

pub fn exists(key: &str, name: &str) -> bool {
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
        .is_ok()
    }
}

pub fn read(key: &str, name: &str) -> Option<String> {
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then(|| {
        let end = text.iter().position(|unit| *unit == 0);
        String::from_utf16_lossy(&text[..end.unwrap_or(text.len())])
    })
}

pub fn write(key: &str, name: &str, text: &str) -> io::Result<()> {
    let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    outcome(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            REG_SZ.0,
            Some(text.as_ptr().cast()),
            (text.len() * size_of::<u16>()) as u32,
        )
    })
}

pub fn remove_value(key: &str, name: &str) -> io::Result<()> {
    removed(unsafe {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name))
    })
}

pub fn remove_tree(key: &str) -> io::Result<()> {
    removed(unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) })
}

pub fn tell_windows() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

#[test]
fn a_key_is_written_found_and_removed() {
    let key = format!("Software\\RustyTeamsTest-{}", std::process::id());
    let below = format!("{key}\\shell");
    assert!(!exists(&below, "name"));
    write(&below, "name", "text").unwrap();
    write(&key, "other", "").unwrap();
    assert!(exists(&below, "name") && exists(&key, "other"));
    assert_eq!(read(&below, "name").as_deref(), Some("text"));
    assert_eq!(read(&key, "missing"), None);
    remove_value(&key, "other").unwrap();
    remove_value(&key, "other").unwrap();
    assert!(!exists(&key, "other"));
    remove_tree(&key).unwrap();
    remove_tree(&key).unwrap();
    assert!(!exists(&below, "name"));
}
