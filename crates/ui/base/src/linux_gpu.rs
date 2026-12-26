//! Leaves a sleeping second graphics chip asleep.
//!
//! The Vulkan loader starts the driver of every chip, also of the one a hybrid laptop keeps
//! powered down. Closing that driver at quit wakes the chip again, which takes over a second.
//! So before GPUI loads Vulkan, the drivers of chips the app has no use for are named in
//! `VK_LOADER_DRIVERS_DISABLE`. That is done only when the chip sleeps at that moment, so nothing
//! draws on it, has no screen, and a Vulkan driver for the chip with the screen is installed. Any
//! other computer keeps all its drivers. Should that driver not support the chip after all, GPUI
//! draws with OpenGL or in software.
//! Two chips of one vendor share a driver, so they are left alone too.
//!
//! The variable is for the app and its hidden browser only: links, files and agents the user opens
//! start without it (see [`keep_from`]).

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

const DISABLE_ENV: &str = "VK_LOADER_DRIVERS_DISABLE";
/// Ends the app's own value, so it is told from one the user set. It names no driver. The agent
/// runner and the vendored `GraphicalEnvironment::apply_to` look for it too.
const OWN_MARK: &str = "rusty-teams-sleeping-gpu";
/// With one of these set the user has chosen the chip or the drivers.
const USER_CHOICES: [&str; 10] = [
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES",
    "VK_LOADER_DRIVERS_SELECT",
    "VK_LOADER_DEVICE_SELECT",
    "MESA_VK_DEVICE_SELECT",
    "DRI_PRIME",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__VK_LAYER_NV_optimus",
    "ZED_DEVICE_ID",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Vendor {
    Nvidia,
    Amd,
    Intel,
}

impl Vendor {
    fn from_id(id: &str) -> Option<Vendor> {
        match id {
            "0x10de" => Some(Vendor::Nvidia),
            "0x1002" => Some(Vendor::Amd),
            "0x8086" => Some(Vendor::Intel),
            _ => None,
        }
    }

    /// Parts of the file names of this vendor's Vulkan drivers.
    fn driver_names(self) -> &'static [&'static str] {
        match self {
            Vendor::Nvidia => &["nvidia", "nouveau"],
            Vendor::Amd => &["radeon", "amd"],
            Vendor::Intel => &["intel"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Chip {
    vendor: Option<Vendor>,
    /// The firmware's primary chip, which the desktop starts on.
    primary: bool,
    has_screen: bool,
    /// Powered down now. A chip that only may sleep can be the one the desktop draws on.
    asleep: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisableListAction {
    Leave,
    Remove,
    Recompute,
}

/// Decide what to do with the inherited list before inspecting the hardware.
/// A choice is presence-based, so an empty variable is still a choice.
fn disable_list_action(own: Option<&OsStr>, user_choice: Option<&OsStr>) -> DisableListAction {
    // Only our marked value is replaceable; any other value is left alone.
    if own.is_some_and(|value| !is_own(value)) {
        return DisableListAction::Leave;
    }
    if user_choice.is_some() {
        return if own.is_some() {
            DisableListAction::Remove
        } else {
            DisableListAction::Leave
        };
    }
    DisableListAction::Recompute
}

/// Call before any thread starts and before GPUI opens a window.
pub fn leave_sleeping_chips_alone() {
    let own = std::env::var_os(DISABLE_ENV);
    let user_choice = USER_CHOICES.iter().find_map(|name| std::env::var_os(name));
    match disable_list_action(own.as_deref(), user_choice.as_deref()) {
        DisableListAction::Leave => return,
        DisableListAction::Remove => {
            unsafe { std::env::remove_var(DISABLE_ENV) };
            return;
        }
        DisableListAction::Recompute => {}
    }
    let disabled = drivers_to_disable(
        &chips(Path::new("/sys/class/drm")),
        &installed_drivers(&driver_folders()),
    );
    match disabled {
        Some(value) => {
            log::info!("Vulkan drivers of sleeping graphics chips left out: {value}");
            unsafe { std::env::set_var(DISABLE_ENV, value) };
        }
        // A restart of the app inherits the value of the last run; the screens may have changed.
        None if own.is_some() => unsafe { std::env::remove_var(DISABLE_ENV) },
        None => {}
    }
}

/// Takes the app's own choice out of a program it starts. A value the user set stays.
pub fn keep_from(command: &mut std::process::Command) {
    if std::env::var_os(DISABLE_ENV).is_some_and(|value| is_own(&value)) {
        command.env_remove(DISABLE_ENV);
    }
}

fn is_own(value: &OsStr) -> bool {
    value.to_string_lossy().ends_with(OWN_MARK)
}

fn drivers_to_disable(chips: &[Chip], installed: &[String]) -> Option<String> {
    let in_use: Vec<&Chip> = chips.iter().filter(|chip| chip.has_screen).collect();
    if !in_use.iter().any(|chip| chip.primary) {
        return None;
    }
    let mut used = Vec::new();
    for chip in in_use {
        let vendor = chip.vendor?;
        let has_driver = installed
            .iter()
            .any(|file| vendor.driver_names().iter().any(|name| file.contains(name)));
        if !has_driver {
            return None;
        }
        used.push(vendor);
    }
    let mut names = Vec::new();
    for chip in chips {
        let Some(vendor) = chip.vendor else { continue };
        // A driver serves every chip of its vendor, so none of them may be needed.
        let all_sleep = chips
            .iter()
            .filter(|other| other.vendor == Some(vendor))
            .all(|other| other.asleep && !other.has_screen);
        if !all_sleep || used.contains(&vendor) {
            continue;
        }
        for name in vendor.driver_names() {
            let pattern = format!("*{name}*");
            if !names.contains(&pattern) {
                names.push(pattern);
            }
        }
    }
    (!names.is_empty()).then(|| {
        names.push(OWN_MARK.to_owned());
        names.join(",")
    })
}

/// The graphics chips below `root`, a `/sys/class/drm`: `card0` is a chip, `card0-DP-1` an
/// output of it.
fn chips(root: &Path) -> Vec<Chip> {
    let names: Vec<String> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let read = |path: PathBuf| {
        fs::read_to_string(path)
            .map(|text| text.trim().to_owned())
            .unwrap_or_default()
    };
    names
        .iter()
        .filter(|name| {
            name.strip_prefix("card").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .map(|card| {
            let device = root.join(card).join("device");
            let output = format!("{card}-");
            Chip {
                vendor: Vendor::from_id(&read(device.join("vendor"))),
                primary: read(device.join("boot_vga")) == "1",
                has_screen: names.iter().any(|name| {
                    name.starts_with(&output) && read(root.join(name).join("status")) == "connected"
                }),
                asleep: read(device.join("power/runtime_status")) == "suspended",
            }
        })
        .collect()
}

/// The system folders the Vulkan loader looks for drivers in.
fn driver_folders() -> Vec<PathBuf> {
    let list = |name: &str, default: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    let shared = list("XDG_DATA_DIRS", "/usr/local/share:/usr/share");
    let config = list("XDG_CONFIG_DIRS", "/etc/xdg");
    shared
        .split(':')
        .chain(config.split(':'))
        .chain(["/etc", "/usr/local/share", "/usr/share"])
        .filter(|folder| !folder.is_empty())
        .map(|folder| Path::new(folder).join("vulkan/icd.d"))
        .collect()
}

fn installed_drivers(folders: &[PathBuf]) -> Vec<String> {
    folders
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".json"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(vendor: Vendor, primary: bool, has_screen: bool, asleep: bool) -> Chip {
        Chip {
            vendor: Some(vendor),
            primary,
            has_screen,
            asleep,
        }
    }

    fn all_drivers() -> Vec<String> {
        ["intel_icd.json", "nvidia_icd.json", "radeon_icd.json"]
            .map(str::to_owned)
            .to_vec()
    }

    fn disabled(chips: &[Chip]) -> Option<String> {
        drivers_to_disable(chips, &all_drivers())
    }

    #[test]
    fn a_sleeping_second_chip_of_any_vendor_is_left_out() {
        use Vendor::{Amd, Intel, Nvidia};
        for (screen, second, expected) in [
            (Amd, Nvidia, "*nvidia*,*nouveau*"),
            (Intel, Nvidia, "*nvidia*,*nouveau*"),
            (Intel, Amd, "*radeon*,*amd*"),
        ] {
            assert_eq!(
                disabled(&[
                    chip(second, false, false, true),
                    chip(screen, true, true, false)
                ]),
                Some(format!("{expected},{OWN_MARK}"))
            );
        }
    }

    #[test]
    fn other_computers_keep_all_drivers() {
        use Vendor::{Amd, Intel, Nvidia};
        let laptop = chip(Amd, true, true, false);
        // One chip; a second one that is awake, as when the desktop draws on it, or with a screen; two chips of one vendor.
        assert_eq!(disabled(std::slice::from_ref(&laptop)), None);
        for second in [
            chip(Nvidia, false, false, false),
            chip(Nvidia, false, true, true),
            chip(Amd, false, false, true),
        ] {
            assert_eq!(disabled(&[laptop.clone(), second]), None);
        }
        // No screen known, or only on a chip the desktop did not start on.
        assert_eq!(disabled(&[]), None);
        assert_eq!(
            disabled(&[
                chip(Intel, true, false, true),
                chip(Nvidia, false, true, true)
            ]),
            None
        );
        // A chip of an unknown vendor runs the screen.
        let unknown = Chip {
            vendor: None,
            ..laptop.clone()
        };
        assert_eq!(disabled(&[unknown, chip(Nvidia, false, false, true)]), None);
        // The chip with the screen has no Vulkan driver.
        assert_eq!(
            drivers_to_disable(
                &[laptop, chip(Nvidia, false, false, true)],
                &["nvidia_icd.json".to_owned()]
            ),
            None
        );
    }

    #[test]
    fn chips_are_read_with_their_outputs() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("card1/device/vendor", "0x10de\n");
        write("card1/device/boot_vga", "0\n");
        write("card1/device/power/runtime_status", "suspended\n");
        write("card1-DP-1/status", "disconnected\n");
        write("card12/device/vendor", "0x1002\n");
        write("card12/device/boot_vga", "1\n");
        write("card12/device/power/runtime_status", "active\n");
        write("card12-eDP-1/status", "connected\n");
        write("renderD128/device/vendor", "0x10de\n");
        let mut found = chips(root.path());
        found.sort_by_key(|chip| chip.primary);
        assert_eq!(
            found,
            [
                chip(Vendor::Nvidia, false, false, true),
                chip(Vendor::Amd, true, true, false)
            ]
        );
    }

    #[test]
    fn an_explicit_driver_choice_replaces_only_the_apps_inherited_value() {
        use DisableListAction::{Leave, Recompute, Remove};

        let inherited = format!("*nouveau*,{OWN_MARK}");
        let user_value = OsStr::new("*nouveau*");
        let choice = OsStr::new("1");
        let empty_choice = OsStr::new("");
        for (own, user_choice, expected) in [
            (Some(OsStr::new(&inherited)), Some(choice), Remove),
            (Some(OsStr::new(&inherited)), Some(empty_choice), Remove),
            (Some(OsStr::new(&inherited)), None, Recompute),
            (Some(user_value), Some(choice), Leave),
            (Some(user_value), None, Leave),
            (None, Some(choice), Leave),
            (None, None, Recompute),
        ] {
            assert_eq!(disable_list_action(own, user_choice), expected);
        }
    }

    #[test]
    fn only_the_apps_own_value_is_told_as_its_own() {
        assert!(is_own(OsStr::new(&format!("*nvidia*,{OWN_MARK}"))));
        assert!(!is_own(OsStr::new("*nvidia*")));
    }
}
