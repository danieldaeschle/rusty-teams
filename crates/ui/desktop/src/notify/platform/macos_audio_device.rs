//! Reads device-wide CoreAudio properties of an output device for the sound diagnostics.
//!
//! The buffer frame size is the value this process sees. WebRTC's call playout runs in
//! the same process, so it is the size the call's audio unit works with.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{from_mut, from_ref, null};

use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_foundation_sys::string::CFStringRef;

#[repr(C)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}

const fn four_char(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

const SYSTEM_OBJECT: u32 = 1;
const UNKNOWN_OBJECT: u32 = 0;
const SCOPE_GLOBAL: u32 = four_char(b"glob");
const ELEMENT_MAIN: u32 = 0;
const TRANSLATE_UID_TO_DEVICE: u32 = four_char(b"uidd");
const DEVICE_UID: u32 = four_char(b"uid ");
const NOMINAL_SAMPLE_RATE: u32 = four_char(b"nsrt");
const BUFFER_FRAME_SIZE: u32 = four_char(b"fsiz");

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DeviceState {
    pub nominal_rate: f64,
    pub buffer_frames: u32,
}

fn address(selector: u32) -> PropertyAddress {
    PropertyAddress {
        selector,
        scope: SCOPE_GLOBAL,
        element: ELEMENT_MAIN,
    }
}

/// Reads one fixed-size property. `T` must be the plain C type CoreAudio writes.
fn read_property<T: Copy + Default>(
    object: u32,
    selector: u32,
    qualifier: Option<&CFStringRef>,
) -> Option<T> {
    let address = address(selector);
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    let (qualifier_size, qualifier) = match qualifier {
        Some(reference) => (
            size_of::<CFStringRef>() as u32,
            from_ref(reference).cast::<c_void>(),
        ),
        None => (0, null()),
    };
    // SAFETY: `address` and `value` live for the call, `size` matches `value`, and the
    // qualifier, when present, points at a CFStringRef as the UID translation expects.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address,
            qualifier_size,
            qualifier,
            &mut size,
            from_mut(&mut value).cast::<c_void>(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

pub(crate) fn device_for_uid(uid: &str) -> Option<u32> {
    let uid = CFString::new(uid);
    let reference = uid.as_concrete_TypeRef();
    read_property::<u32>(SYSTEM_OBJECT, TRANSLATE_UID_TO_DEVICE, Some(&reference))
        .filter(|device| *device != UNKNOWN_OBJECT)
}

pub(crate) fn uid_of_device(device: u32) -> Option<String> {
    let uid = read_property::<usize>(device, DEVICE_UID, None)? as CFStringRef;
    // SAFETY: CoreAudio hands over a CFString that the caller releases.
    (!uid.is_null()).then(|| unsafe { CFString::wrap_under_create_rule(uid) }.to_string())
}

/// The device's nominal sample rate and buffer frame size, by CoreAudio device UID.
pub(crate) fn read_state(uid: &str) -> Option<DeviceState> {
    let device = device_for_uid(uid)?;
    Some(DeviceState {
        nominal_rate: read_property::<f64>(device, NOMINAL_SAMPLE_RATE, None)?,
        buffer_frames: read_property::<u32>(device, BUFFER_FRAME_SIZE, None)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_uid_has_no_state() {
        assert_eq!(read_state("no-such-device-uid"), None);
    }
}
