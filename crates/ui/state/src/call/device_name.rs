use app_base::ui_locale::tr;
use calling::camera::DEFAULT_CAMERA_LABEL;
use calling::{DeviceChoice, DeviceEntry};

/// What the device menus show. Devices have names of their own, "Default device" is ours.
pub fn device_name(entry: &DeviceEntry) -> String {
    match &entry.choice {
        DeviceChoice::Device(_) => entry.label.clone(),
        DeviceChoice::SystemDefault if entry.label == DEFAULT_CAMERA_LABEL => {
            tr("calls.prejoin.default_camera")
        }
        DeviceChoice::SystemDefault => tr("calls.prejoin.default_device"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_default_entries_are_translated() {
        let _lock = app_base::ui_locale::locale_test_lock();
        app_base::ui_locale::apply_locale("de");
        let entry = |choice, label: &str| {
            device_name(&DeviceEntry {
                choice,
                label: label.to_owned(),
            })
        };
        let camera = calling::camera_entries(&[]).remove(0);
        assert_eq!(device_name(&camera), "Standardkamera");
        assert_eq!(
            entry(DeviceChoice::SystemDefault, "Default device"),
            "Standardgerät"
        );
        let own = DeviceChoice::Device("usb".into());
        assert_eq!(entry(own, "Default camera"), "Default camera");
        app_base::ui_locale::apply_locale("en");
    }
}
