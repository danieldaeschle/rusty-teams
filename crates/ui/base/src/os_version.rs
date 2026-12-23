//! The operating system with its version, as a bug report needs it: `Linux (Fedora 43)`,
//! `Windows 11 25H2 (build 26200)`, `macOS 26.1`.

use std::sync::OnceLock;

/// Longest text taken from the system. The values end up in an issue draft.
#[cfg(any(target_os = "linux", windows, test))]
const MAX_CHARS: usize = 60;

/// Read once: Help asks for it on every draw. The name alone when the version cannot be read.
pub fn label() -> &'static str {
    static LABEL: OnceLock<String> = OnceLock::new();
    LABEL.get_or_init(read)
}

/// The desktops the session names, `ubuntu, GNOME` for `ubuntu:GNOME`. `None` off Linux.
pub fn desktop() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        desktop_label(&std::env::var("XDG_CURRENT_DESKTOP").ok()?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn read() -> String {
    let in_flatpak = std::env::var_os("FLATPAK_ID").is_some();
    os_release_paths(in_flatpak)
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map_or_else(|| "Linux".to_owned(), |text| linux_label(&text))
}

#[cfg(windows)]
fn read() -> String {
    windows_label(
        &registry_text("InstallationType").unwrap_or_default(),
        &registry_text("ProductName").unwrap_or_default(),
        &registry_text("CurrentBuildNumber").unwrap_or_default(),
        &registry_text("DisplayVersion").unwrap_or_default(),
    )
}

#[cfg(target_os = "macos")]
fn read() -> String {
    let version = objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion();
    macos_label(
        version.majorVersion,
        version.minorVersion,
        version.patchVersion,
    )
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn read() -> String {
    std::env::consts::OS.to_owned()
}

/// Inside a Flatpak `/etc/os-release` describes the runtime. Only the host file counts there.
#[cfg(target_os = "linux")]
fn os_release_paths(in_flatpak: bool) -> &'static [&'static str] {
    if in_flatpak {
        &["/run/host/os-release"]
    } else {
        &["/etc/os-release", "/usr/lib/os-release"]
    }
}

#[cfg(any(target_os = "linux", test))]
fn linux_label(os_release: &str) -> String {
    let field = |key: &str| {
        os_release
            .lines()
            .filter_map(|line| line.trim().split_once('='))
            .filter(|(name, _)| *name == key)
            .map(|(_, value)| clean(value.trim().trim_matches(['"', '\''])))
            .find(|value| !value.is_empty())
    };
    let Some(name) = field("NAME") else {
        return "Linux".to_owned();
    };
    let name = short_name(&name);
    // Debian testing and sid have a codename only.
    match field("VERSION_ID").or_else(|| field("VERSION_CODENAME")) {
        Some(version) => format!("Linux ({name} {version})"),
        None => format!("Linux ({name})"),
    }
}

/// `Fedora Linux` is `Fedora`. `Arch Linux` stays, because "Arch" alone also means the CPU.
/// Names of several words, such as `Red Hat Enterprise Linux`, stay as well.
#[cfg(any(target_os = "linux", test))]
fn short_name(name: &str) -> &str {
    if let Some(short) = name.strip_suffix(" GNU/Linux") {
        return short;
    }
    match name.strip_suffix(" Linux") {
        Some(short) if short != "Arch" && !short.contains(' ') => short,
        _ => name,
    }
}

#[cfg(any(target_os = "linux", test))]
fn desktop_label(value: &str) -> Option<String> {
    let names: Vec<&str> = value
        .split(':')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    (!names.is_empty()).then(|| clean(&names.join(", ")))
}

/// `ProductName` still says "Windows 10" on Windows 11, so the build decides. Only a server
/// is named by its product.
#[cfg(any(windows, test))]
fn windows_label(installation: &str, product: &str, build: &str, release: &str) -> String {
    const FIRST_WINDOWS_10_BUILD: u32 = 10_240;
    const FIRST_WINDOWS_11_BUILD: u32 = 22_000;
    let Ok(number) = build.trim().parse::<u32>() else {
        return "Windows".to_owned();
    };
    let server = installation.starts_with("Server") && !product.trim().is_empty();
    let name = if server {
        clean(product)
    } else if number >= FIRST_WINDOWS_11_BUILD {
        "Windows 11".to_owned()
    } else if number >= FIRST_WINDOWS_10_BUILD {
        "Windows 10".to_owned()
    } else {
        "Windows".to_owned()
    };
    match clean(release) {
        release if release.is_empty() => format!("{name} (build {number})"),
        release => format!("{name} {release} (build {number})"),
    }
}

#[cfg(any(target_os = "macos", test))]
fn macos_label(major: isize, minor: isize, patch: isize) -> String {
    // There is no macOS 16: a build made with an SDK before 26 is told 16 on macOS 26.
    let major = if major == 16 { 26 } else { major };
    if patch > 0 {
        format!("macOS {major}.{minor}.{patch}")
    } else {
        format!("macOS {major}.{minor}")
    }
}

#[cfg(any(target_os = "linux", windows, test))]
fn clean(value: &str) -> String {
    let text: String = value
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_CHARS)
        .collect();
    text.trim().to_owned()
}

#[cfg(windows)]
fn registry_text(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, w};
    let mut buffer = [0u16; 256];
    let mut bytes = size_of_val(&buffer) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status.is_err() {
        return None;
    }
    let end = buffer.iter().position(|unit| *unit == 0)?;
    Some(String::from_utf16_lossy(&buffer[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_names_the_distribution_and_its_version() {
        for (os_release, expected) in [
            (
                "NAME=\"Fedora Linux\"\nVERSION_ID=43\n",
                "Linux (Fedora 43)",
            ),
            (
                "NAME=\"Ubuntu\"\nVERSION_ID=\"26.04\"\n",
                "Linux (Ubuntu 26.04)",
            ),
            (
                "NAME='Linux Mint'\nVERSION_ID='22.2'\n",
                "Linux (Linux Mint 22.2)",
            ),
            (
                "NAME=\"Debian GNU/Linux\"\nVERSION_ID=\"13\"\nVERSION_CODENAME=trixie\n",
                "Linux (Debian 13)",
            ),
            (
                "NAME=\"Debian GNU/Linux\"\nVERSION_CODENAME=forky\n",
                "Linux (Debian forky)",
            ),
            (
                "NAME=\"openSUSE Tumbleweed\"\nVERSION_ID=\"20261220\"\n",
                "Linux (openSUSE Tumbleweed 20261220)",
            ),
            (
                "NAME=\"Red Hat Enterprise Linux\"\nVERSION_ID=\"10.1\"\n",
                "Linux (Red Hat Enterprise Linux 10.1)",
            ),
        ] {
            assert_eq!(linux_label(os_release), expected);
        }
    }

    #[test]
    fn a_rolling_distribution_has_no_version() {
        assert_eq!(
            linux_label("NAME=\"CachyOS Linux\"\nID=cachyos\nBUILD_ID=rolling\n"),
            "Linux (CachyOS)"
        );
        assert_eq!(linux_label("NAME=\"Arch Linux\"\n"), "Linux (Arch Linux)");
    }

    #[test]
    fn a_broken_os_release_still_names_the_system() {
        for os_release in ["", "NAME=\n", "NAME=\"\"\nVERSION_ID=1\n", "no equals sign"] {
            assert_eq!(linux_label(os_release), "Linux");
        }
        let long = linux_label(&format!("NAME=\"{}\"\n", "x".repeat(5000)));
        assert_eq!(long.len(), "Linux ()".len() + MAX_CHARS);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_flatpak_never_names_its_runtime() {
        assert_eq!(os_release_paths(true), ["/run/host/os-release"]);
        assert_eq!(os_release_paths(false)[0], "/etc/os-release");
    }

    #[test]
    fn the_desktop_lists_every_name_of_the_session() {
        assert_eq!(desktop_label("KDE").as_deref(), Some("KDE"));
        assert_eq!(
            desktop_label("ubuntu:GNOME").as_deref(),
            Some("ubuntu, GNOME")
        );
        assert_eq!(desktop_label(" : "), None);
    }

    #[test]
    fn windows_11_is_told_by_its_build() {
        let client = |build, release| windows_label("Client", "Windows 10 Pro", build, release);
        assert_eq!(client("26200", "25H2"), "Windows 11 25H2 (build 26200)");
        assert_eq!(client("19045", "22H2"), "Windows 10 22H2 (build 19045)");
        assert_eq!(client("22000", ""), "Windows 11 (build 22000)");
        assert_eq!(client("", "25H2"), "Windows");
        assert_eq!(
            windows_label("Server", "Windows Server 2025 Standard", "26100", "24H2"),
            "Windows Server 2025 Standard 24H2 (build 26100)"
        );
    }

    #[test]
    fn macos_shows_a_patch_number_only_when_there_is_one() {
        assert_eq!(macos_label(26, 1, 0), "macOS 26.1");
        assert_eq!(macos_label(26, 7, 4), "macOS 26.7.4");
        assert_eq!(macos_label(15, 7, 2), "macOS 15.7.2");
        assert_eq!(macos_label(16, 1, 0), "macOS 26.1");
    }

    #[test]
    fn this_system_has_a_label() {
        assert!(!label().is_empty());
        assert!(!label().contains('\n'));
    }
}
