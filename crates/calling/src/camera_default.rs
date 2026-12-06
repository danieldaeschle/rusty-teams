//! Which camera "Default camera" opens. On macOS this is the camera macOS
//! itself prefers (`AVCaptureDevice.systemPreferredCamera`), so the default
//! follows the system as microphones and speakers do. Other platforms open
//! the first listed camera.

/// Position in `listed` (camera unique ids, in list order) of the camera the
/// default choice opens: the first id of `preferred` (most wanted first) that
/// is listed, else the first listed camera. `None` for an empty list.
pub fn default_position(listed: &[String], preferred: &[Option<String>]) -> Option<usize> {
    preferred
        .iter()
        .flatten()
        .find_map(|id| listed.iter().position(|known| known == id))
        .or_else(|| (!listed.is_empty()).then_some(0))
}

/// The unique ids of the cameras macOS prefers, most wanted first: the system
/// preferred camera (the user's pick), then AVFoundation's default video
/// device. nokhwa does not list Continuity Camera devices, so an iPhone that
/// macOS prefers is not matched and the next candidate opens.
#[cfg(target_os = "macos")]
pub fn preferred_ids() -> Vec<Option<String>> {
    objc2::rc::autoreleasepool(|_| vec![mac::system_preferred(), mac::default_for_video()])
}

#[cfg(not(target_os = "macos"))]
pub fn preferred_ids() -> Vec<Option<String>> {
    Vec::new()
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeVideo: &'static NSString;
    }

    fn device_class() -> Option<&'static AnyClass> {
        AnyClass::get(c"AVCaptureDevice")
    }

    fn unique_id(device: Option<Retained<AnyObject>>) -> Option<String> {
        let device = device?;
        let id: Option<Retained<NSString>> = unsafe { msg_send![&device, uniqueID] };
        id.map(|id| id.to_string())
            .filter(|id| !id.trim().is_empty())
    }

    /// `+[AVCaptureDevice systemPreferredCamera]`, macOS 13 and later.
    pub(super) fn system_preferred() -> Option<String> {
        let class = device_class()?;
        let device: Option<Retained<AnyObject>> =
            unsafe { msg_send![class, systemPreferredCamera] };
        unique_id(device)
    }

    /// `+[AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo]`.
    pub(super) fn default_for_video() -> Option<String> {
        let class = device_class()?;
        let device: Option<Retained<AnyObject>> =
            unsafe { msg_send![class, defaultDeviceWithMediaType: AVMediaTypeVideo] };
        unique_id(device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn the_system_preferred_camera_wins_when_listed() {
        let listed = ids(&["facetime", "iphone", "usb"]);
        let preferred = [Some("usb".to_owned()), Some("facetime".to_owned())];
        assert_eq!(default_position(&listed, &preferred), Some(2));
    }

    #[test]
    fn the_default_video_device_follows_when_the_preferred_one_is_missing() {
        let listed = ids(&["facetime", "iphone", "usb"]);
        let preferred = [Some("gone".to_owned()), Some("iphone".to_owned())];
        assert_eq!(default_position(&listed, &preferred), Some(1));
        let preferred = [None, Some("iphone".to_owned())];
        assert_eq!(default_position(&listed, &preferred), Some(1));
    }

    #[test]
    fn the_first_camera_opens_when_macos_names_none_that_is_listed() {
        let listed = ids(&["facetime", "usb"]);
        assert_eq!(default_position(&listed, &[None, None]), Some(0));
        assert_eq!(
            default_position(&listed, &[Some("gone".to_owned())]),
            Some(0)
        );
        assert_eq!(default_position(&listed, &[]), Some(0));
    }

    #[test]
    fn no_camera_means_no_position() {
        assert_eq!(default_position(&[], &[Some("usb".to_owned())]), None);
    }
}
