/*
 * Copyright 2022 l1npengtul <l1npengtul@protonmail.com> / The Nokhwa Contributors
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

// rusty-teams patch: silence upstream warnings, path dependencies are not capped.
#![allow(warnings, clippy::all, clippy::pedantic)]
#![allow(clippy::missing_errors_doc)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::too_many_lines)]

//! # nokhwa-bindings-windows
//! This crate is the `MediaFoundation` bindings for the `nokhwa` crate.
//!
//! It is not meant for general consumption. If you are looking for a Windows camera capture crate, consider using `nokhwa` with feature `input-msmf`.
//!
//! No support or API stability will be given. Subject to change at any time.

/// rusty-teams patch: the frame rate of a Media Foundation ratio (numerator in the high 32 bits,
/// denominator in the low 32 bits), rounded, so 30000/1001 counts as 30. 0 for an invalid ratio.
#[allow(dead_code)]
fn rounded_rate(ratio: u64) -> u32 {
    let (numerator, denominator) = (ratio >> 32, ratio & 0xFFFF_FFFF);
    if denominator == 0 {
        return 0;
    }
    ((numerator + denominator / 2) / denominator) as u32
}

/// rusty-teams patch: the system's mask, if it is complete and covers the whole frame.
#[cfg_attr(not(windows), allow(dead_code))]
fn whole_frame_mask(
    cells: &[u8],
    (width, height): (i32, i32),
    [left, top, right, bottom]: [i32; 4],
    person: [i32; 4],
    (frame_width, frame_height): (u32, u32),
) -> Option<nokhwa_core::buffer::PersonMask> {
    let (width, height) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let count = width.checked_mul(height).filter(|&count| count > 0)?;
    let near = |edge: i32, wanted: u32| {
        (i64::from(edge) - i64::from(wanted)).unsigned_abs() <= u64::from(frame_width / 64)
    };
    if !(near(left, 0) && near(top, 0) && near(right, frame_width) && near(bottom, frame_height)) {
        return None;
    }
    let cells = cells.get(..count)?;
    // The mask covers `left..right` of the frame, which can be a few pixels less than all of it.
    let source = |size: usize, frame: u32, from: i32, to: i32| -> Vec<usize> {
        let (from, length) = (from as f32, (to - from).max(1) as f32);
        (0..size)
            .map(|cell| {
                let pixel = (cell as f32 + 0.5) * frame as f32 / size as f32;
                let at = (pixel - from) / length * size as f32;
                (at.max(0.) as usize).min(size - 1)
            })
            .collect()
    };
    let columns = source(width, frame_width, left, right);
    let rows = source(height, frame_height, top, bottom);
    // Cells outside this box count as background whatever they say. An empty box is not filled in.
    let [person_left, person_top, person_right, person_bottom] = person;
    let known = person_right > person_left && person_bottom > person_top;
    let within = |column: usize, row: usize| {
        !known
            || (person_left..=person_right).contains(&(column as i32))
                && (person_top..=person_bottom).contains(&(row as i32))
    };
    let mut placed = Vec::with_capacity(count);
    for &row in &rows {
        for &column in &columns {
            let cell = cells[row * width + column];
            placed.push(if within(column, row) { cell } else { 0 });
        }
    }
    Some(nokhwa_core::buffer::PersonMask {
        width,
        height,
        cells: placed,
    })
}

// rusty-teams patch: return the activation object itself, never an index into
// a second enumeration that may have changed after a hotplug.
fn find_device<T, D, E>(
    devices: Vec<T>,
    mut matching_descriptor: impl FnMut(&T) -> Result<Option<D>, E>,
) -> Result<Option<(T, D)>, E> {
    for device in devices {
        if let Some(descriptor) = matching_descriptor(&device)? {
            return Ok(Some((device, descriptor)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::rounded_rate;

    #[test]
    fn a_shifted_link_activates_the_matching_object_or_nothing() {
        let select = |devices| {
            super::find_device(devices, |link: &&str| {
                Ok::<_, ()>((*link == "B").then_some("Camera B"))
            })
            .unwrap()
        };
        assert_eq!(select(vec!["A", "B", "C"]), Some(("B", "Camera B")));
        assert_eq!(select(vec!["B", "C"]), Some(("B", "Camera B")));
        assert_eq!(select(vec!["A", "C"]), None);
    }

    fn ratio(numerator: u64, denominator: u64) -> u64 {
        (numerator << 32) | denominator
    }

    #[test]
    fn a_system_mask_counts_only_when_it_is_complete_and_covers_the_frame() {
        let cells = [255u8; 8];
        let mask = |size, area| super::whole_frame_mask(&cells, size, area, [0; 4], (1280, 720));
        let full = [0, 0, 1280, 720];
        assert_eq!(mask((4, 2), full).unwrap().cells.len(), 8);
        assert!(mask((4, 2), [0, 0, 1279, 719]).is_some());
        assert!(mask((4, 3), full).is_none(), "cells missing");
        assert!(mask((0, 2), full).is_none());
        assert!(mask((-4, 2), full).is_none());
        assert!(mask((4, 2), [320, 0, 960, 720]).is_none(), "only the middle");
    }

    #[test]
    fn a_system_mask_lies_where_the_camera_says() {
        let cells: Vec<u8> = (0..10).map(|cell| cell * 10 + 5).collect();
        let place = |covered, person| {
            super::whole_frame_mask(&cells, (10, 1), covered, person, (1280, 10))
                .unwrap()
                .cells
        };
        assert_eq!(place([0, 0, 1280, 10], [0; 4]), cells);
        assert_eq!(place([0, 0, 1280, 10], [0, 0, 9, 0]), cells);
        let cut = place([0, 0, 1280, 10], [2, 0, 4, 1]);
        assert_eq!(cut, [0, 0, 25, 35, 45, 0, 0, 0, 0, 0]);
        // 448 cells over 16..1264: the cell at pixel 30 of the frame is the fifth, not the tenth.
        let fine: Vec<u8> = (0..448u32).map(|cell| (cell % 256) as u8).collect();
        let moved =
            super::whole_frame_mask(&fine, (448, 1), [16, 0, 1264, 10], [0; 4], (1280, 10));
        assert_eq!(moved.unwrap().cells[10], 5);
    }

    #[test]
    fn a_rate_is_the_numerator_over_the_denominator() {
        assert_eq!(rounded_rate(ratio(30, 1)), 30);
        assert_eq!(rounded_rate(ratio(60, 2)), 30);
        assert_eq!(rounded_rate(ratio(30_000, 1001)), 30);
        assert_eq!(rounded_rate(ratio(10_000_000, 333_333)), 30);
        assert_eq!(rounded_rate(ratio(15, 1)), 15);
        assert_eq!(rounded_rate(ratio(30, 0)), 0);
        assert_eq!(rounded_rate(ratio(u64::from(u32::MAX), 1)), u32::MAX);
    }
}

#[cfg(all(windows, not(feature = "docs-only")))]
pub mod wmf {
    use nokhwa_core::error::NokhwaError;
    use nokhwa_core::types::{
        ApiBackend, CameraControl, CameraFormat, CameraIndex, CameraInfo, ControlValueDescription,
        ControlValueSetter, FrameFormat, KnownCameraControl, KnownCameraControlFlag, Resolution,
        PERSON_MASK_CONTROL,
    };
    use nokhwa_core::buffer::PersonMask;
    use once_cell::sync::OnceCell;
    use std::ffi::c_void;
    use std::{
        borrow::Cow,
        cell::Cell,
        mem::MaybeUninit,
        time::Duration,
    };
    use windows::Win32::Media::DirectShow::{CameraControl_Flags_Auto, CameraControl_Flags_Manual};
    use windows::Win32::Media::MediaFoundation::{
        MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
        MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    };
    use windows::{
        core::{IUnknown, Interface, GUID, PWSTR},
        Win32::{
            Media::{
                DirectShow::{
                    CameraControl_Exposure, CameraControl_Focus, CameraControl_Iris,
                    CameraControl_Pan, CameraControl_Tilt, CameraControl_Zoom, IAMCameraControl,
                    IAMVideoProcAmp, VideoProcAmp_BacklightCompensation, VideoProcAmp_Brightness,
                    VideoProcAmp_ColorEnable, VideoProcAmp_Contrast, VideoProcAmp_Gain,
                    VideoProcAmp_Gamma, VideoProcAmp_Hue, VideoProcAmp_Saturation,
                    VideoProcAmp_Sharpness, VideoProcAmp_WhiteBalance,
                },
                KernelStreaming::{
                    GUID_NULL, KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_MASK,
                    KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK,
                    KSPROPERTY_CAMERACONTROL_EXTENDED_BACKGROUNDSEGMENTATION,
                },
                MediaFoundation::{
                    IMFActivate, IMFAttributes, IMFExtendedCameraControl,
                    IMFExtendedCameraController, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
                    MFCreateAttributes, MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources,
                    MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_API_VERSION,
                    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_FRAME_RATE,
                    MF_MT_FRAME_SIZE,
                    MF_MT_SUBTYPE, MF_READWRITE_DISABLE_CONVERTERS, MFGetService,
                    MFSampleExtension_CaptureMetadata, MF_CAPTURE_ENGINE_MEDIASOURCE,
                    MF_CAPTURE_METADATA_FRAME_BACKGROUND_MASK,
                },
            },
            System::Com::{CoIncrementMTAUsage, CoTaskMemFree},
        },
    };

    // See: https://gix.github.io/media-types/#major-types
    const MF_VIDEO_FORMAT_YUY2: GUID = GUID::from_values(
        0x3259_5559,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    );
    const MF_VIDEO_FORMAT_MJPEG: GUID = GUID::from_values(
        0x4750_4A4D,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    );
    const MF_VIDEO_FORMAT_GRAY: GUID = GUID::from_values(
        0x3030_3859,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    );
    const MF_VIDEO_FORMAT_NV12: GUID = GUID::from_values(
        0x3231_564E,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    );
    const MF_VIDEO_FORMAT_RGB24: GUID = GUID::from_values(
        0x0000_0014,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
    );

    const MEDIA_FOUNDATION_FIRST_VIDEO_STREAM: u32 = 0xFFFF_FFFC;
    const MF_SOURCE_READER_MEDIASOURCE: u32 = 0xFFFF_FFFF;

    // const CAM_CTRL_AUTO: i32 = 0x0001;
    // const CAM_CTRL_MANUAL: i32 = 0x0002;

    // macro_rules! define_controls {
    //     ( $( ($key:expr => ($property:ident, $min:ident, $max:ident, $step:ident, $default:ident, $flag:ident)) )* ) => {
    //         $(
    //         $key => {
    //             if let Err(why) = unsafe {
    //                     video_proc_amp.GetRange(
    //                         $property.0,
    //                         &mut $min,
    //                         &mut $max,
    //                         &mut $step,
    //                         &mut $default,
    //                         &mut $flag,
    //                     )
    //                 } {
    //                     return Err(NokhwaError::GetPropertyError {
    //                         property: stringify!($key).to_string(),
    //                         error: why.to_string()
    //                     });
    //                 }
    //         }
    //         )*
    //     };
    //     ( $( ($key:expr : ($property:ident, $value:ident, $flag:ident)) )* ) => {
    //         $(
    //         $key => {
    //             if let Err(why) = unsafe {
    //                 video_proc_amp.Get($property.0, &mut $value, &mut $flag)
    //                 } {
    //                     return Err(NokhwaError::GetPropertyError {
    //                         property: stringify!($key).to_string(),
    //                         error: why.to_string()
    //                     });
    //                 }
    //         }
    //         )*
    //     };
    // }

    fn guid_to_frameformat(guid: GUID) -> Option<FrameFormat> {
        match guid {
            MF_VIDEO_FORMAT_NV12 => Some(FrameFormat::NV12),
            MF_VIDEO_FORMAT_RGB24 => Some(FrameFormat::RAWBGR),
            MF_VIDEO_FORMAT_GRAY => Some(FrameFormat::GRAY),
            MF_VIDEO_FORMAT_YUY2 => Some(FrameFormat::YUYV),
            MF_VIDEO_FORMAT_MJPEG => Some(FrameFormat::MJPEG),
            _ => None,
        }
    }

    /// rusty-teams patch: the rate a media type runs at once it is set. Upstream also listed the
    /// bounds of its range, so a type running at 15 fps counted as a 30 fps one.
    fn native_rate(media_type: &IMFMediaType) -> u32 {
        unsafe { media_type.GetUINT64(&MF_MT_FRAME_RATE) }.map_or(0, crate::rounded_rate)
    }

    /// rusty-teams patch: Media Foundation is in use while this lives. `MFStartup` and `MFShutdown`
    /// count, so every camera and every listing holds its own session. Upstream kept one flag and
    /// its own camera count: closing one camera could shut Media Foundation down while another
    /// was being opened.
    struct MfSession;

    impl MfSession {
        fn start() -> Result<Self, NokhwaError> {
            // Cameras are opened and closed on changing threads. Upstream initialised COM on the
            // first one and uninitialised it on the last one. This keeps the multithreaded
            // apartment for the whole process, for every thread that has no own one.
            static COM: OnceCell<()> = OnceCell::new();
            let failed = |why: windows::core::Error| NokhwaError::InitializeError {
                backend: ApiBackend::MediaFoundation,
                error: why.to_string(),
            };
            COM.get_or_try_init(|| unsafe { CoIncrementMTAUsage() }.map(|_| ()))
                .map_err(failed)?;
            unsafe { MFStartup(MF_API_VERSION, MFSTARTUP_NOSOCKET) }.map_err(failed)?;
            Ok(Self)
        }
    }

    impl Drop for MfSession {
        fn drop(&mut self) {
            let _ = unsafe { MFShutdown() };
        }
    }

    /// rusty-teams patch: an activated camera. It stays reserved until it is shut down, releasing
    /// the references is not enough. Upstream skipped that when opening failed after the
    /// activation.
    struct CameraSource {
        activate: IMFActivate,
        source: IMFMediaSource,
    }

    impl Drop for CameraSource {
        fn drop(&mut self) {
            // The source reader may have shut the source down already, then these only return an
            // error.
            unsafe {
                let _ = self.source.Shutdown();
                let _ = self.activate.ShutdownObject();
            }
        }
    }

    fn query_activate_pointers(_session: &MfSession) -> Result<Vec<IMFActivate>, NokhwaError> {
        let mut attributes: Option<IMFAttributes> = None;
        if let Err(why) = unsafe { MFCreateAttributes(&mut attributes, 1) } {
            return Err(NokhwaError::GetPropertyError {
                property: "IMFAttributes".to_string(),
                error: why.to_string(),
            });
        }

        let attributes = match attributes {
            Some(attr) => {
                if let Err(why) = unsafe {
                    attr.SetGUID(
                        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                    )
                } {
                    return Err(NokhwaError::SetPropertyError {
                        property: "GUID MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE".to_string(),
                        value: "MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID".to_string(),
                        error: why.to_string(),
                    });
                }
                attr
            }
            None => {
                return Err(NokhwaError::SetPropertyError {
                    property: "GUID MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE".to_string(),
                    value: "MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID".to_string(),
                    error: "Call to IMFAttributes::SetGUID failed - IMFAttributes is None"
                        .to_string(),
                });
            }
        };

        let mut count: u32 = 0;
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();

        if let Err(why) = unsafe { MFEnumDeviceSources(&attributes, &mut activates, &mut count) } {
            return Err(NokhwaError::StructureError {
                structure: "MFEnumDeviceSources".to_string(),
                error: why.to_string(),
            });
        }

        // rusty-teams patch: the caller owns the array and each reference in it. Upstream cloned
        // the references and leaked both.
        let mut device_list = vec![];
        if !activates.is_null() {
            unsafe {
                for index in 0..count as usize {
                    device_list.extend(activates.add(index).read());
                }
                CoTaskMemFree(Some(activates.cast::<c_void>().cast_const()));
            }
        }

        Ok(device_list)
    }

    fn activate_to_descriptors(
        index: CameraIndex,
        imf_activate: &IMFActivate,
    ) -> Result<CameraInfo, NokhwaError> {
        let mut pwstr_name = PWSTR(&mut 0_u16);
        let mut len_pwstrname = 0;
        let mut pwstr_symlink = PWSTR(&mut 0_u16);
        let mut len_pwstrsymlink = 0;

        if let Err(why) = unsafe {
            imf_activate.GetAllocatedString(
                &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME,
                &mut pwstr_name,
                &mut len_pwstrname,
            )
        } {
            return Err(NokhwaError::GetPropertyError {
                property: "MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME".to_string(),
                error: why.to_string(),
            });
        }

        if let Err(why) = unsafe {
            imf_activate.GetAllocatedString(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
                &mut pwstr_symlink,
                &mut len_pwstrsymlink,
            )
        } {
            return Err(NokhwaError::GetPropertyError {
                property: "MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK".to_string(),
                error: why.to_string(),
            });
        }

        if pwstr_name.is_null() {
            return Err(NokhwaError::GetPropertyError {
                property: "MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME".to_string(),
                error: "Call to IMFActivate::GetAllocatedString failed - PWSTR is null".to_string(),
            });
        }
        if pwstr_symlink.is_null() {
            return Err(NokhwaError::GetPropertyError {
                property: "MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK".to_string(),
                error: "Call to IMFActivate::GetAllocatedString failed - PWSTR is null".to_string(),
            });
        }

        let name = unsafe {
            pwstr_name
                .to_string()
                .map_err(|x| NokhwaError::StructureError {
                    structure: "PWSTR/String - Name".to_string(),
                    error: x.to_string(),
                })?
        };
        let symlink = unsafe {
            pwstr_symlink
                .to_string()
                .map_err(|x| NokhwaError::StructureError {
                    structure: "PWSTR/String - Symlink".to_string(),
                    error: x.to_string(),
                })?
        };

        Ok(CameraInfo::new(
            &name,
            "MediaFoundation Camera",
            &symlink,
            index,
        ))
    }

    pub fn query_media_foundation_descriptors() -> Result<Vec<CameraInfo>, NokhwaError> {
        let session = MfSession::start()?;
        let mut device_list = vec![];

        for (index, activate_ptr) in query_activate_pointers(&session)?.into_iter().enumerate() {
            device_list.push(activate_to_descriptors(
                CameraIndex::Index(index as u32),
                &activate_ptr,
            )?);
        }
        Ok(device_list)
    }

    #[derive(Copy, Clone, Debug, PartialOrd, PartialEq, Eq)]
    enum MFControlId {
        ProcAmpBoolean(i32),
        ProcAmpRange(i32),
        CCValue(i32),
        CCRange(i32),
    }

    #[allow(clippy::cast_sign_loss)]
    fn kcc_to_i32(kcc: KnownCameraControl) -> Option<MFControlId> {
        let control_id = match kcc {
            KnownCameraControl::Brightness => MFControlId::ProcAmpRange(VideoProcAmp_Brightness.0),
            KnownCameraControl::Contrast => MFControlId::ProcAmpRange(VideoProcAmp_Contrast.0),
            KnownCameraControl::Hue => MFControlId::ProcAmpRange(VideoProcAmp_Hue.0),
            KnownCameraControl::Saturation => MFControlId::ProcAmpRange(VideoProcAmp_Saturation.0),
            KnownCameraControl::Sharpness => MFControlId::ProcAmpRange(VideoProcAmp_Sharpness.0),
            KnownCameraControl::Gamma => MFControlId::ProcAmpRange(VideoProcAmp_Gamma.0),
            KnownCameraControl::WhiteBalance => {
                MFControlId::ProcAmpRange(VideoProcAmp_WhiteBalance.0)
            }
            KnownCameraControl::BacklightComp => {
                MFControlId::ProcAmpBoolean(VideoProcAmp_BacklightCompensation.0)
            }
            KnownCameraControl::Gain => MFControlId::ProcAmpRange(VideoProcAmp_Gain.0),
            KnownCameraControl::Pan => MFControlId::CCRange(CameraControl_Pan.0),
            KnownCameraControl::Tilt => MFControlId::CCRange(CameraControl_Tilt.0),
            KnownCameraControl::Zoom => MFControlId::CCRange(CameraControl_Zoom.0),
            KnownCameraControl::Exposure => MFControlId::CCValue(CameraControl_Exposure.0),
            KnownCameraControl::Iris => MFControlId::CCValue(CameraControl_Iris.0),
            KnownCameraControl::Focus => MFControlId::CCValue(CameraControl_Focus.0),
            KnownCameraControl::Other(o) => {
                if o == VideoProcAmp_ColorEnable.0 as u128 {
                    MFControlId::ProcAmpRange(o as i32)
                } else {
                    return None;
                }
            }
        };

        Some(control_id)
    }

    // rusty-teams patch: Windows Studio Effects computes a person mask on the NPU and hands it out
    // with the frame it belongs to.
    struct SystemMask {
        control: IMFExtendedCameraControl,
        /// What the user chose in the Windows camera settings, for instance the system blur.
        before: u64,
        on: bool,
    }

    impl SystemMask {
        fn of(source: &IMFMediaSource) -> Option<Self> {
            let mut controller = std::ptr::null_mut();
            let control = unsafe {
                MFGetService(
                    source,
                    &GUID_NULL,
                    &IMFExtendedCameraController::IID,
                    &mut controller,
                )
                .ok()?;
                IMFExtendedCameraController::from_raw(controller)
                    .GetExtendedCameraControl(
                        MF_CAPTURE_ENGINE_MEDIASOURCE.0,
                        KSPROPERTY_CAMERACONTROL_EXTENDED_BACKGROUNDSEGMENTATION.0 as u32,
                    )
                    .ok()?
            };
            let offers = unsafe { control.GetCapabilities() };
            (offers & KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_MASK != 0).then(|| Self {
                before: unsafe { control.GetFlags() },
                control,
                on: false,
            })
        }

        fn set(&mut self, on: bool) -> windows::core::Result<()> {
            let flags = if on {
                KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_MASK
            } else {
                self.before
            };
            unsafe {
                self.control.SetFlags(flags)?;
                self.control.CommitSettings()?;
            }
            self.on = on;
            Ok(())
        }
    }

    fn person_mask(sample: &IMFSample, format: &CameraFormat) -> Option<PersonMask> {
        let blob = unsafe {
            let metadata: IUnknown = sample.GetUnknown(&MFSampleExtension_CaptureMetadata).ok()?;
            let metadata: IMFAttributes = metadata.cast().ok()?;
            let (mut data, mut length) = (std::ptr::null_mut(), 0);
            metadata
                .GetAllocatedBlob(
                    &MF_CAPTURE_METADATA_FRAME_BACKGROUND_MASK,
                    &mut data,
                    &mut length,
                )
                .ok()?;
            let blob = std::slice::from_raw_parts(data, length as usize).to_vec();
            CoTaskMemFree(Some(data.cast()));
            blob
        };
        if blob.len() < std::mem::size_of::<KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK>() {
            return None;
        }
        let header = unsafe {
            blob.as_ptr()
                .cast::<KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK>()
                .read_unaligned()
        };
        let covered = header.MaskCoverageBoundingBox;
        let person = header.ForegroundBoundingBox;
        super::whole_frame_mask(
            &blob[std::mem::offset_of!(KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK, MaskData)..],
            (header.MaskResolution.cx, header.MaskResolution.cy),
            [covered.left, covered.top, covered.right, covered.bottom],
            [person.left, person.top, person.right, person.bottom],
            (format.width(), format.height()),
        )
    }

    pub struct MediaFoundationDevice {
        is_open: Cell<bool>,
        device_specifier: CameraInfo,
        device_format: CameraFormat,
        // rusty-teams patch: the system mask, released before the camera shuts down.
        system_mask: Option<SystemMask>,
        last_mask: Option<PersonMask>,
        source_reader: IMFSourceReader,
        /// Wallclock instant captured when the stream was started.
        /// MF sample timestamps are relative to stream start, so
        /// `stream_epoch + sample_time` gives us an absolute wallclock.
        stream_epoch: Option<Duration>,
        // rusty-teams patch: the reader reported an error or the end of the stream.
        stream_ended: bool,
        // rusty-teams patch: fields drop in this order, so the reader above goes first, then the
        // camera is shut down, then Media Foundation.
        _camera: CameraSource,
        _session: MfSession,
    }

    impl MediaFoundationDevice {
        pub fn new(index: CameraIndex) -> Result<Self, NokhwaError> {
            // rusty-teams patch: declared first, so it also ends last when opening fails.
            let session = MfSession::start()?;
            let devices = query_activate_pointers(&session)?;
            let missing = || NokhwaError::OpenDeviceError(index.to_string(), "No device".into());
            let (activate, device_descriptor) = match &index {
                CameraIndex::Index(i) => {
                    let device = devices.into_iter().nth(*i as usize).ok_or_else(missing)?;
                    let descriptor = activate_to_descriptors(index.clone(), &device)?;
                    (device, descriptor)
                }
                CameraIndex::String(link) => super::find_device(devices, |device| {
                    let descriptor = activate_to_descriptors(index.clone(), device)?;
                    Ok::<_, NokhwaError>(
                        descriptor
                            .misc()
                            .eq_ignore_ascii_case(link)
                            .then_some(descriptor),
                    )
                })?
                .ok_or_else(missing)?,
            };
            let source = unsafe { activate.ActivateObject::<IMFMediaSource>() }
                .map_err(|why| NokhwaError::OpenDeviceError(index.to_string(), why.to_string()))?;
            let camera = CameraSource { activate, source };

            let source_reader_attr = {
                let attr = match {
                    let mut attr: Option<IMFAttributes> = None;

                    if let Err(why) = unsafe { MFCreateAttributes(&mut attr, 3) } {
                        return Err(NokhwaError::StructureError {
                            structure: "MFCreateAttributes".to_string(),
                            error: why.to_string(),
                        });
                    }
                    attr
                } {
                    Some(imf_attr) => imf_attr,
                    None => {
                        return Err(NokhwaError::StructureError {
                            structure: "MFCreateAttributes".to_string(),
                            error: "Attributee Alloc Failure".to_string(),
                        });
                    }
                };

                if let Err(why) =
                    unsafe { attr.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, u32::from(true)) }
                {
                    return Err(NokhwaError::SetPropertyError {
                        property: "MF_READWRITE_DISABLE_CONVERTERS".to_string(),
                        value: u32::from(true).to_string(),
                        error: why.to_string(),
                    });
                }

                attr
            };

            let source_reader = match unsafe {
                MFCreateSourceReaderFromMediaSource(&camera.source, &source_reader_attr)
            } {
                Ok(sr) => sr,
                Err(why) => {
                    return Err(NokhwaError::StructureError {
                        structure: "MFCreateSourceReaderFromMediaSource".to_string(),
                        error: why.to_string(),
                    })
                }
            };

            Ok(MediaFoundationDevice {
                system_mask: SystemMask::of(&camera.source),
                last_mask: None,
                is_open: Cell::new(false),
                device_specifier: device_descriptor,
                device_format: CameraFormat::default(),
                source_reader,
                stream_epoch: None,
                stream_ended: false,
                _camera: camera,
                _session: session,
            })
        }
        //
        // pub fn with_string(unique_id: &[u16]) -> Result<Self, NokhwaError> {
        //     let devicelist = query_media_foundation_descriptors()?;
        //     let mut id_eq = None;
        //
        //     for mfdev in devicelist {
        //         if (mfdev.symlink() as &[u16]) == unique_id {
        //             id_eq = Some(mfdev.index().as_index()?);
        //             break;
        //         }
        //     }
        //
        //     match id_eq {
        //         Some(index) => Self::new(index),
        //         None => {
        //             return Err(BindingError::DeviceOpenFailError(
        //                 std::str::from_utf8(
        //                     &unique_id.iter().map(|x| *x as u8).collect::<Vec<u8>>(),
        //                 )
        //                 .unwrap_or("")
        //                 .to_string(),
        //                 "Not Found".to_string(),
        //             ))
        //         }
        //     }
        // }

        pub fn index(&self) -> &CameraIndex {
            self.device_specifier.index()
        }

        pub fn name(&self) -> String {
            self.device_specifier.human_name()
        }

        pub fn symlink(&self) -> String {
            self.device_specifier.misc()
        }

        pub fn compatible_format_list(&mut self) -> Result<Vec<CameraFormat>, NokhwaError> {
            let mut camera_format_list = vec![];
            let mut index = 0;

            while let Ok(media_type) = unsafe {
                self.source_reader
                    .GetNativeMediaType(MEDIA_FOUNDATION_FIRST_VIDEO_STREAM, index)
            } {
                index += 1;
                let fourcc = match unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) } {
                    Ok(fcc) => fcc,
                    Err(why) => {
                        return Err(NokhwaError::GetPropertyError {
                            property: "MF_MT_SUBTYPE".to_string(),
                            error: why.to_string(),
                        })
                    }
                };

                let (width, height) = match unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) } {
                    Ok(res_u64) => {
                        let width = (res_u64 >> 32) as u32;
                        let height = res_u64 as u32; // the cast will truncate the upper bits
                        (width, height)
                    }
                    Err(why) => {
                        return Err(NokhwaError::GetPropertyError {
                            property: "MF_MT_FRAME_SIZE".to_string(),
                            error: why.to_string(),
                        })
                    }
                };

                // rusty-teams patch: one rate per media type, see `native_rate`.
                let frame_rate = native_rate(&media_type);

                let frame_fmt = match guid_to_frameformat(fourcc) {
                    Some(fcc) => fcc,
                    None => continue,
                };

                if frame_rate != 0 {
                    camera_format_list.push(CameraFormat::new(
                        Resolution::new(width, height),
                        frame_fmt,
                        frame_rate,
                    ));
                }
            }
            Ok(camera_format_list)
        }

        pub fn control(&self, control: KnownCameraControl) -> Result<CameraControl, NokhwaError> {
            let camera_control = unsafe {
                let mut receiver: MaybeUninit<IAMCameraControl> = MaybeUninit::uninit();
                let ptr_receiver = receiver.as_mut_ptr();
                if let Err(why) = self.source_reader.GetServiceForStream(
                    MF_SOURCE_READER_MEDIASOURCE,
                    &GUID_NULL,
                    &IAMCameraControl::IID,
                    ptr_receiver
                        .cast::<IAMCameraControl>()
                        .cast::<*mut c_void>(),
                ) {
                    return Err(NokhwaError::SetPropertyError {
                        property: "MF_SOURCE_READER_MEDIASOURCE".to_string(),
                        value: "IAMCameraControl".to_string(),
                        error: why.to_string(),
                    });
                }
                receiver.assume_init()
            };
            let video_proc_amp = unsafe {
                let mut receiver: MaybeUninit<IAMVideoProcAmp> = MaybeUninit::uninit();
                let ptr_receiver = receiver.as_mut_ptr();
                if let Err(why) = self.source_reader.GetServiceForStream(
                    MF_SOURCE_READER_MEDIASOURCE,
                    &GUID_NULL,
                    &IAMVideoProcAmp::IID,
                    ptr_receiver.cast::<IAMVideoProcAmp>().cast::<*mut c_void>(),
                ) {
                    return Err(NokhwaError::SetPropertyError {
                        property: "MF_SOURCE_READER_MEDIASOURCE".to_string(),
                        value: "IAMVideoProcAmp".to_string(),
                        error: why.to_string(),
                    });
                }
                receiver.assume_init()
            };

            let mut min = 0;
            let mut max = 0;
            let mut step = 0;
            let mut default = 0;
            let mut value = 0;
            let mut flag = 0;

            let control_id = kcc_to_i32(control).ok_or(NokhwaError::SetPropertyError {
                property: "CameraControl".to_string(),
                value: control.to_string(),
                error: "Does not exist".to_string(),
            })?;

            let ctrl_value_set = match control_id {
                MFControlId::ProcAmpBoolean(id) => unsafe {
                    if let Err(why) = video_proc_amp.GetRange(
                        id,
                        &mut min,
                        &mut max,
                        &mut step,
                        &mut default,
                        &mut flag,
                    ) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Range", control_id, control),
                            error: why.to_string(),
                        });
                    }
                    if let Err(why) = video_proc_amp.Get(id, &mut value, &mut flag) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Value", control_id, control),
                            error: why.to_string(),
                        });
                    }

                    let boolval = value != 0;
                    let booldef = default != 0;
                    ControlValueDescription::Boolean {
                        value: boolval,
                        default: booldef,
                    }
                },
                MFControlId::ProcAmpRange(id) => unsafe {
                    if let Err(why) = video_proc_amp.GetRange(
                        id,
                        &mut min,
                        &mut max,
                        &mut step,
                        &mut default,
                        &mut flag,
                    ) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Range", control_id, control),
                            error: why.to_string(),
                        });
                    }
                    if let Err(why) = video_proc_amp.Get(id, &mut value, &mut flag) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Value", control_id, control),
                            error: why.to_string(),
                        });
                    }
                    ControlValueDescription::IntegerRange {
                        min: i64::from(min),
                        max: i64::from(max),
                        value: i64::from(value),
                        step: i64::from(step),
                        default: i64::from(default),
                    }
                },
                MFControlId::CCValue(id) => unsafe {
                    if let Err(why) = camera_control.GetRange(
                        id,
                        &mut min,
                        &mut max,
                        &mut step,
                        &mut default,
                        &mut flag,
                    ) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Range", control_id, control),
                            error: why.to_string(),
                        });
                    }
                    if let Err(why) = camera_control.Get(id, &mut value, &mut flag) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Value", control_id, control),
                            error: why.to_string(),
                        });
                    }

                    ControlValueDescription::Integer {
                        value: i64::from(value),
                        default: i64::from(default),
                        step: i64::from(step),
                    }
                },
                MFControlId::CCRange(id) => unsafe {
                    if let Err(why) = camera_control.GetRange(
                        id,
                        &mut min,
                        &mut max,
                        &mut step,
                        &mut default,
                        &mut flag,
                    ) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Range", control_id, control),
                            error: why.to_string(),
                        });
                    }
                    if let Err(why) = camera_control.Get(id, &mut value, &mut flag) {
                        return Err(NokhwaError::GetPropertyError {
                            property: format!("{:?}: {} - Value", control_id, control),
                            error: why.to_string(),
                        });
                    }
                    ControlValueDescription::IntegerRange {
                        min: i64::from(min),
                        max: i64::from(max),
                        value: i64::from(value),
                        step: i64::from(step),
                        default: i64::from(default),
                    }
                },
            };

            let is_manual = if flag == CameraControl_Flags_Manual.0 {
                KnownCameraControlFlag::Manual
            } else {
                KnownCameraControlFlag::Automatic
            };

            Ok(CameraControl::new(
                control,
                control.to_string(),
                ctrl_value_set,
                vec![is_manual],
                true,
            ))
        }

        pub fn set_control(
            &mut self,
            control: KnownCameraControl,
            value: ControlValueSetter,
        ) -> Result<(), NokhwaError> {
            // rusty-teams patch: see `SystemMask`.
            if control == KnownCameraControl::Other(PERSON_MASK_CONTROL) {
                let on = matches!(value, ControlValueSetter::Boolean(true));
                let failed = |error: String| NokhwaError::SetPropertyError {
                    property: "person mask".to_string(),
                    value: on.to_string(),
                    error,
                };
                self.last_mask = None;
                return match &mut self.system_mask {
                    Some(mask) => mask.set(on).map_err(|why| failed(why.to_string())),
                    None => Err(failed("the camera has none".to_string())),
                };
            }
            let current_value = self.control(control)?;

            let camera_control = unsafe {
                let mut receiver: MaybeUninit<IAMCameraControl> = MaybeUninit::uninit();
                let ptr_receiver = receiver.as_mut_ptr();
                if let Err(why) = self.source_reader.GetServiceForStream(
                    MF_SOURCE_READER_MEDIASOURCE,
                    &GUID_NULL,
                    &IAMCameraControl::IID,
                    ptr_receiver
                        .cast::<IAMCameraControl>()
                        .cast::<*mut c_void>(),
                ) {
                    return Err(NokhwaError::SetPropertyError {
                        property: "MF_SOURCE_READER_MEDIASOURCE".to_string(),
                        value: "IAMCameraControl".to_string(),
                        error: why.to_string(),
                    });
                }
                receiver.assume_init()
            };
            let video_proc_amp = unsafe {
                let mut receiver: MaybeUninit<IAMVideoProcAmp> = MaybeUninit::uninit();
                let ptr_receiver = receiver.as_mut_ptr();
                if let Err(why) = self.source_reader.GetServiceForStream(
                    MF_SOURCE_READER_MEDIASOURCE,
                    &GUID_NULL,
                    &IAMVideoProcAmp::IID,
                    ptr_receiver.cast::<IAMVideoProcAmp>().cast::<*mut c_void>(),
                ) {
                    return Err(NokhwaError::SetPropertyError {
                        property: "MF_SOURCE_READER_MEDIASOURCE".to_string(),
                        value: "IAMVideoProcAmp".to_string(),
                        error: why.to_string(),
                    });
                }
                receiver.assume_init()
            };

            let control_id = kcc_to_i32(control).ok_or(NokhwaError::SetPropertyError {
                property: "CameraControl".to_string(),
                value: control.to_string(),
                error: "Does not exist".to_string(),
            })?;

            let ctrl_value = match value {
                ControlValueSetter::Integer(i) => i as i32,
                ControlValueSetter::Boolean(b) => i32::from(b),
                v => {
                    return Err(NokhwaError::StructureError {
                        structure: format!("ControlValueSetter {}", v),
                        error: "invalid value type".to_string(),
                    })
                }
            };

            let flag = current_value
                .flag()
                .get(0)
                .map(|x| {
                    if *x == KnownCameraControlFlag::Automatic {
                        CameraControl_Flags_Auto
                    } else {
                        CameraControl_Flags_Manual
                    }
                })
                .ok_or(NokhwaError::StructureError {
                    structure: "KnownCameraControlFlag".to_string(),
                    error: "could not cast to i32".to_string(),
                })?;

            match control_id {
                MFControlId::ProcAmpBoolean(id) | MFControlId::ProcAmpRange(id) => unsafe {
                    if let Err(why) = video_proc_amp.Set(id, ctrl_value, flag.0) {
                        return Err(NokhwaError::SetPropertyError {
                            property: control.to_string(),
                            value: ctrl_value.to_string(),
                            error: why.to_string(),
                        });
                    }
                },
                MFControlId::CCValue(id) | MFControlId::CCRange(id) => unsafe {
                    if let Err(why) = camera_control.Set(id, ctrl_value, flag.0) {
                        return Err(NokhwaError::SetPropertyError {
                            property: control.to_string(),
                            value: ctrl_value.to_string(),
                            error: why.to_string(),
                        });
                    }
                },
            }

            Ok(())
        }

        #[allow(clippy::cast_sign_loss)]
        pub fn format_refreshed(&mut self) -> Result<CameraFormat, NokhwaError> {
            match unsafe {
                self.source_reader
                    .GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32)
            } {
                Ok(media_type) => {
                    let resolution = match unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) } {
                        Ok(res) => {
                            let width = (res >> 32) as u32;
                            let height = ((res << 32) >> 32) as u32;

                            Resolution {
                                width_x: width,
                                height_y: height,
                            }
                        }
                        Err(why) => {
                            return Err(NokhwaError::GetPropertyError {
                                property: "MF_MT_FRAME_SIZE".to_string(),
                                error: why.to_string(),
                            })
                        }
                    };

                    let frame_rate = match unsafe { media_type.GetUINT64(&MF_MT_FRAME_RATE) } {
                        // rusty-teams patch: upstream read the denominator as the rate.
                        Ok(fps) => crate::rounded_rate(fps),
                        Err(why) => {
                            return Err(NokhwaError::GetPropertyError {
                                property: "MF_MT_FRAME_RATE".to_string(),
                                error: why.to_string(),
                            })
                        }
                    };

                    let format = match unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) } {
                        Ok(fcc) => match guid_to_frameformat(fcc) {
                            Some(ff) => ff,
                            None => {
                                return Err(NokhwaError::GetPropertyError {
                                    property: "MF_MT_SUBTYPE".to_string(),
                                    error: "Unknown".to_string(),
                                })
                            }
                        },
                        Err(why) => {
                            return Err(NokhwaError::GetPropertyError {
                                property: "MF_MT_SUBTYPE".to_string(),
                                error: why.to_string(),
                            })
                        }
                    };

                    let cfmt = CameraFormat::new(resolution, format, frame_rate);
                    self.device_format = cfmt;

                    Ok(cfmt)
                }
                Err(why) => Err(NokhwaError::GetPropertyError {
                    property: "MF_SOURCE_READER_FIRST_VIDEO_STREAM".to_string(),
                    error: why.to_string(),
                }),
            }
        }

        pub fn format(&self) -> CameraFormat {
            self.device_format
        }

        pub fn set_format(&mut self, format: CameraFormat) -> Result<(), NokhwaError> {
            // We need to make sure to use all the original attributes of the IMFMediaType to avoid problems.
            // Otherwise, constructing IMFMediaType from scratch can sometimes fail due to not exactly matching.
            // Therefore, we search for the first media_type that matches and also works correctly.

            let mut last_error: Option<NokhwaError> = None;

            let mut index = 0;
            while let Ok(media_type) = unsafe {
                self.source_reader
                    .GetNativeMediaType(MEDIA_FOUNDATION_FIRST_VIDEO_STREAM, index)
            } {
                index += 1;
                let fourcc = match unsafe { media_type.GetGUID(&MF_MT_SUBTYPE) } {
                    Ok(fcc) => fcc,
                    Err(why) => {
                        return Err(NokhwaError::GetPropertyError {
                            property: "MF_MT_SUBTYPE".to_string(),
                            error: why.to_string(),
                        })
                    }
                };

                let frame_fmt = match guid_to_frameformat(fourcc) {
                    Some(fcc) => fcc,
                    None => continue,
                };

                if frame_fmt != format.format() {
                    continue;
                }

                let (width, height) = match unsafe { media_type.GetUINT64(&MF_MT_FRAME_SIZE) } {
                    Ok(res_u64) => {
                        let width = (res_u64 >> 32) as u32;
                        let height = res_u64 as u32; // the cast will truncate the upper bits
                        (width, height)
                    }
                    Err(why) => {
                        return Err(NokhwaError::GetPropertyError {
                            property: "MF_MT_FRAME_SIZE".to_string(),
                            error: why.to_string(),
                        })
                    }
                };

                if (Resolution {
                    width_x: width,
                    height_y: height,
                }) != format.resolution()
                {
                    continue;
                }

                // rusty-teams patch: one rate per media type, see `native_rate`.
                let frame_rate = native_rate(&media_type);

                if frame_rate == format.frame_rate() {
                    let result = unsafe {
                        self.source_reader.SetCurrentMediaType(
                            MEDIA_FOUNDATION_FIRST_VIDEO_STREAM,
                            None,
                            &media_type,
                        )
                    };

                    match result {
                        Ok(_) => {
                            self.device_format = format;
                            self.format_refreshed()?;
                            return Ok(());
                        }
                        Err(why) => {
                            last_error = Some(NokhwaError::SetPropertyError {
                                property: "MEDIA_FOUNDATION_FIRST_VIDEO_STREAM".to_string(),
                                value: format!("{media_type:?}"),
                                error: why.to_string(),
                            });
                        }
                    }
                }
            }

            if let Some(err) = last_error {
                return Err(err);
            }

            Err(NokhwaError::InitializeError {
                backend: ApiBackend::MediaFoundation,
                error: "Failed to fulfill requested format".to_string(),
            })
        }

        pub fn is_stream_open(&self) -> bool {
            self.is_open.get()
        }

        pub fn start_stream(&mut self) -> Result<(), NokhwaError> {
            if let Err(why) = unsafe {
                self.source_reader
                    .SetStreamSelection(MEDIA_FOUNDATION_FIRST_VIDEO_STREAM, true)
            } {
                return Err(NokhwaError::OpenStreamError(why.to_string()));
            }

            self.stream_epoch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok();
            self.is_open.set(true);
            Ok(())
        }

        pub fn raw_bytes(&mut self) -> Result<(Cow<'_, [u8]>, Option<Duration>), NokhwaError> {
            // rusty-teams patch: the reader must not be used again after it reported an error.
            if self.stream_ended {
                return Err(NokhwaError::ReadFrameError(
                    "the camera stream ended".to_string(),
                ));
            }
            // rusty-teams patch: `ReadSample` overwrites this without releasing it. Upstream put a
            // new sample here, which leaked on every read.
            let mut imf_sample: Option<IMFSample> = None;
            let mut stream_flags = 0;
            let mut sample_time_100ns: i64 = 0;
            if let Err(why) = unsafe {
                self.source_reader.ReadSample(
                    MEDIA_FOUNDATION_FIRST_VIDEO_STREAM,
                    0,
                    None,
                    Some(&mut stream_flags),
                    Some(&mut sample_time_100ns),
                    Some(&mut imf_sample),
                )
            } {
                return Err(NokhwaError::ReadFrameError(why.to_string()));
            }

            // rusty-teams patch: upstream read again until a sample came. At the end of the stream
            // every read returns at once without one, so that loop never ended. A gap goes back to
            // the caller too, so it can stop or give up on a camera that only sends gaps.
            let ended = (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32;
            if stream_flags & ended != 0 {
                self.stream_ended = true;
                return Err(NokhwaError::ReadFrameError(format!(
                    "the camera stream ended (flags {stream_flags:#x})"
                )));
            }

            let imf_sample = match imf_sample {
                Some(sample) => sample,
                None => {
                    // rusty-teams patch: a gap in the stream.
                    return Err(NokhwaError::ReadFrameError("No sample".to_string()));
                }
            };

            // rusty-teams patch: see `SystemMask`.
            self.last_mask = self
                .system_mask
                .as_ref()
                .filter(|mask| mask.on)
                .and_then(|_| person_mask(&imf_sample, &self.device_format));

            // Calculate absolute capture timestamp.
            let capture_ts = if sample_time_100ns > 0 {
                let sample_offset = Duration::from_nanos(sample_time_100ns as u64 * 100);
                self.stream_epoch
                    .and_then(|epoch| epoch.checked_add(sample_offset))
            } else {
                None
            };

            let buffer = match unsafe { imf_sample.ConvertToContiguousBuffer() } {
                Ok(buf) => buf,
                Err(why) => return Err(NokhwaError::ReadFrameError(why.to_string())),
            };

            let mut buffer_valid_length = 0;
            let mut buffer_start_ptr = std::ptr::null_mut::<u8>();

            if let Err(why) =
                unsafe { buffer.Lock(&mut buffer_start_ptr, None, Some(&mut buffer_valid_length)) }
            {
                return Err(NokhwaError::ReadFrameError(why.to_string()));
            }

            if buffer_start_ptr.is_null() {
                return Err(NokhwaError::ReadFrameError(
                    "Buffer Pointer Null".to_string(),
                ));
            }

            if buffer_valid_length == 0 {
                return Err(NokhwaError::ReadFrameError("Buffer Size is 0".to_string()));
            }

            let mut data_slice = Vec::with_capacity(buffer_valid_length as usize);

            unsafe {
                // Copy pointer because we're bout to drop IMFSample
                data_slice.extend_from_slice(std::slice::from_raw_parts_mut(
                    buffer_start_ptr,
                    buffer_valid_length as usize,
                ) as &[u8]);
            }

            Ok((Cow::from(data_slice), capture_ts))
        }

        /// rusty-teams patch: the person mask of the frame `raw_bytes` returned last.
        pub fn take_person_mask(&mut self) -> Option<PersonMask> {
            self.last_mask.take()
        }

        pub fn stop_stream(&mut self) {
            self.stream_epoch = None;
            self.is_open.set(false);
        }
    }

    impl Drop for MediaFoundationDevice {
        fn drop(&mut self) {
            // rusty-teams patch: leave the camera as the user set it up.
            if let Some(mask) = self.system_mask.as_mut().filter(|mask| mask.on) {
                let _ = mask.set(false);
            }
            // swallow errors
            unsafe {
                if self
                    .source_reader
                    .Flush(MEDIA_FOUNDATION_FIRST_VIDEO_STREAM)
                    .is_ok()
                {}
            }
        }
    }
}

#[cfg(any(not(windows), feature = "docs-only"))]
#[allow(clippy::missing_errors_doc)]
#[allow(clippy::unused_self)]
#[allow(clippy::needless_pass_by_value)]
#[allow(clippy::must_use_candidate)]
pub mod wmf {
    use nokhwa_core::error::NokhwaError;
    use nokhwa_core::types::{
        CameraControl, CameraFormat, CameraIndex, CameraInfo, ControlValueSetter,
        KnownCameraControl,
    };
    use std::{borrow::Cow, time::Duration};

    pub fn query_msmf() -> Result<Vec<CameraInfo>, NokhwaError> {
        Err(NokhwaError::NotImplementedError(
            "Not on windows".to_string(),
        ))
    }

    pub struct MediaFoundationDevice {
        camera: CameraIndex,
    }

    impl MediaFoundationDevice {
        pub fn new(_index: CameraIndex) -> Result<Self, NokhwaError> {
            Ok(MediaFoundationDevice {
                camera: CameraIndex::Index(0),
            })
        }

        pub fn index(&self) -> &CameraIndex {
            &self.camera
        }

        pub fn name(&self) -> String {
            String::new()
        }

        pub fn symlink(&self) -> String {
            String::new()
        }

        pub fn compatible_format_list(&mut self) -> Result<Vec<CameraFormat>, NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn control(&self, _control: KnownCameraControl) -> Result<CameraControl, NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn set_control(
            &mut self,
            _control: KnownCameraControl,
            _value: ControlValueSetter,
        ) -> Result<(), NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn format_refreshed(&mut self) -> Result<CameraFormat, NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn format(&self) -> CameraFormat {
            CameraFormat::default()
        }

        pub fn set_format(&mut self, _format: CameraFormat) -> Result<(), NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn is_stream_open(&self) -> bool {
            false
        }

        pub fn start_stream(&mut self) -> Result<(), NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn raw_bytes(&mut self) -> Result<(Cow<'_, [u8]>, Option<Duration>), NokhwaError> {
            Err(NokhwaError::NotImplementedError(
                "Only on Windows".to_string(),
            ))
        }

        pub fn take_person_mask(&mut self) -> Option<nokhwa_core::buffer::PersonMask> {
            None
        }

        pub fn stop_stream(&mut self) {}
    }

    impl Drop for MediaFoundationDevice {
        fn drop(&mut self) {}
    }
}
