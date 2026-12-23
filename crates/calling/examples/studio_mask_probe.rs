//! Asks every camera whether Windows (Studio Effects, on the NPU) hands out a person mask per frame.
//!
//!   studio_mask_probe                                 list cameras and what they offer
//!   studio_mask_probe --check [--camera <part>]       2 s, counts masks, saves nothing
//!   studio_mask_probe --record <dir> --camera <part>  10 s of frames and masks as PNG (stays local)

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows only");
}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    probe::run()
}

#[cfg(windows)]
mod probe {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use windows::Win32::Media::KernelStreaming::*;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::*;
    use windows::core::{GUID, IUnknown, Interface, PWSTR, Result};

    const MASK_HEADER: usize =
        std::mem::offset_of!(KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK, MaskData);

    pub fn run() -> Result<()> {
        let mut record = None;
        let mut wanted = String::new();
        let mut arguments = std::env::args().skip(1);
        let mut check = false;
        while let Some(flag) = arguments.next() {
            if flag == "--check" {
                check = true;
                continue;
            }
            let value = arguments.next().expect("flag value");
            match flag.as_str() {
                "--record" => record = Some(PathBuf::from(value)),
                "--camera" => wanted = value.to_lowercase(),
                other => panic!("unknown flag {other}"),
            }
        }
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            for activate in cameras()? {
                let name = text(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME);
                if !name.to_lowercase().contains(&wanted) {
                    continue;
                }
                println!("== {name}");
                let source: IMFMediaSource = match activate.ActivateObject() {
                    Ok(source) => source,
                    Err(error) => {
                        println!("   does not open: {error}");
                        continue;
                    }
                };
                match segmentation_control(&source) {
                    Ok(control) => {
                        report(&control);
                        if check || record.is_some() {
                            save(&source, &control, record.as_deref())?;
                        }
                    }
                    Err(error) => println!("   no background segmentation control: {error}"),
                }
                let _ = source.Shutdown();
                let _ = activate.ShutdownObject();
            }
            MFShutdown()
        }
    }

    unsafe fn cameras() -> Result<Vec<IMFActivate>> {
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes.expect("attributes");
            attributes.SetGUID(
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
            )?;
            let (mut list, mut count) = (std::ptr::null_mut(), 0u32);
            MFEnumDeviceSources(&attributes, &mut list, &mut count)?;
            let found = (0..count as usize)
                .filter_map(|index| (*list.add(index)).take())
                .collect();
            CoTaskMemFree(Some(list.cast()));
            Ok(found)
        }
    }

    unsafe fn text(activate: &IMFActivate, key: &GUID) -> String {
        unsafe {
            let (mut value, mut length) = (PWSTR::null(), 0u32);
            if activate
                .GetAllocatedString(key, &mut value, &mut length)
                .is_err()
            {
                return "?".to_owned();
            }
            let text = value.to_string().unwrap_or_default();
            CoTaskMemFree(Some(value.0.cast()));
            text
        }
    }

    unsafe fn segmentation_control(source: &IMFMediaSource) -> Result<IMFExtendedCameraControl> {
        unsafe {
            let mut raw = std::ptr::null_mut();
            MFGetService(
                source,
                &GUID::zeroed(),
                &IMFExtendedCameraController::IID,
                &mut raw,
            )?;
            IMFExtendedCameraController::from_raw(raw).GetExtendedCameraControl(
                MF_CAPTURE_ENGINE_MEDIASOURCE.0,
                KSPROPERTY_CAMERACONTROL_EXTENDED_BACKGROUNDSEGMENTATION.0 as u32,
            )
        }
    }

    unsafe fn report(control: &IMFExtendedCameraControl) {
        unsafe {
            let (offers, now) = (control.GetCapabilities(), control.GetFlags());
            let has = |flag: u64| offers & flag != 0;
            println!(
                "   offers {offers:#x} (blur {}, mask {}, portrait blur {}), now {now:#x}",
                has(KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_BLUR),
                has(KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_MASK),
                has(KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_SHALLOWFOCUS),
            );
            let (mut payload, mut length) = (std::ptr::null_mut(), 0u32);
            if control.LockPayload(&mut payload, &mut length).is_ok() {
                let size =
                    std::mem::size_of::<KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_CONFIGCAPS>();
                let count = length as usize / size;
                println!("   payload {length} bytes");
                for index in 0..count.min(12) {
                    let caps = payload
                        .add(length as usize - (count - index) * size)
                        .cast::<KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_CONFIGCAPS>()
                        .read_unaligned();
                    println!(
                        "     {}x{} up to {}/{} fps, mask {}x{}",
                        caps.Resolution.cx,
                        caps.Resolution.cy,
                        caps.MaxFrameRate.Numerator,
                        caps.MaxFrameRate.Denominator,
                        caps.MaskResolution.cx,
                        caps.MaskResolution.cy
                    );
                }
                let _ = control.UnlockPayload();
            }
        }
    }

    unsafe fn save(
        source: &IMFMediaSource,
        control: &IMFExtendedCameraControl,
        directory: Option<&Path>,
    ) -> Result<()> {
        unsafe {
            if let Some(directory) = directory {
                std::fs::create_dir_all(directory).expect("directory");
            }
            let before = control.GetFlags();
            control.SetFlags(KSCAMERA_EXTENDEDPROP_BACKGROUNDSEGMENTATION_MASK)?;
            control.CommitSettings()?;
            let result = frames(source, directory);
            let restored = control
                .SetFlags(before)
                .and_then(|()| control.CommitSettings());
            if let Err(error) = restored {
                println!("   could not set the camera back to {before:#x}: {error}");
            }
            result
        }
    }

    unsafe fn frames(source: &IMFMediaSource, directory: Option<&Path>) -> Result<()> {
        unsafe {
            // Otherwise dropping the reader shuts the camera down before its setting is restored.
            let mut options = None;
            MFCreateAttributes(&mut options, 1)?;
            let options = options.expect("attributes");
            options.SetUINT32(&MF_SOURCE_READER_DISCONNECT_MEDIASOURCE_ON_SHUTDOWN, 1)?;
            let reader = MFCreateSourceReaderFromMediaSource(source, &options)?;
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let (width, height) = (1280usize, 720usize);
            let wanted = (0..)
                .map_while(|index| reader.GetNativeMediaType(stream, index).ok())
                .find(|kind| {
                    kind.GetGUID(&MF_MT_SUBTYPE) == Ok(MFVideoFormat_NV12)
                        && kind.GetUINT64(&MF_MT_FRAME_SIZE)
                            == Ok(((width as u64) << 32) | height as u64)
                });
            let Some(kind) = wanted else {
                println!("   no NV12 {width}x{height}");
                return Ok(());
            };
            reader.SetCurrentMediaType(stream, None, &kind)?;
            let length_of_clip = Duration::from_secs(if directory.is_some() { 10 } else { 2 });
            let started = Instant::now();
            let mut kept: Vec<(u64, Vec<u8>, Option<Vec<u8>>)> = Vec::new();
            while started.elapsed() < length_of_clip {
                let mut sample = None;
                let (mut flags, mut time) = (0u32, 0i64);
                reader.ReadSample(
                    stream,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
                let Some(sample) = sample else { continue };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut data, None, Some(&mut length))?;
                let picture = std::slice::from_raw_parts(data, length as usize).to_vec();
                buffer.Unlock()?;
                kept.push((
                    started.elapsed().as_millis() as u64,
                    picture,
                    mask_blob(&sample),
                ));
            }
            drop(reader);
            let masks = kept.iter().filter(|(_, _, mask)| mask.is_some()).count();
            println!("   {} frames, {masks} with a mask", kept.len());
            let Some(directory) = directory else {
                return Ok(());
            };
            let mut times = Vec::new();
            for (index, (time, picture, mask)) in kept.iter().enumerate() {
                times.push(time.to_string());
                write_picture(
                    &directory.join(format!("raw_{index:04}.png")),
                    picture,
                    width,
                    height,
                );
                if let Some(mask) = mask {
                    write_mask(
                        &directory.join(format!("mask_{index:04}.png")),
                        mask,
                        index == 0,
                    );
                }
            }
            std::fs::write(
                directory.join("clip.json"),
                format!(
                    "{{\"timestamps_ms\":[{}],\"torso\":null,\"person\":null}}",
                    times.join(",")
                ),
            )
            .expect("clip.json");
            Ok(())
        }
    }

    unsafe fn mask_blob(sample: &IMFSample) -> Option<Vec<u8>> {
        unsafe {
            let metadata: IUnknown = sample.GetUnknown(&MFSampleExtension_CaptureMetadata).ok()?;
            let metadata: IMFAttributes = metadata.cast().ok()?;
            let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
            metadata
                .GetAllocatedBlob(
                    &MF_CAPTURE_METADATA_FRAME_BACKGROUND_MASK,
                    &mut data,
                    &mut length,
                )
                .ok()?;
            let blob = std::slice::from_raw_parts(data, length as usize).to_vec();
            CoTaskMemFree(Some(data.cast()));
            Some(blob)
        }
    }

    fn write_mask(path: &Path, blob: &[u8], describe: bool) {
        if blob.len() < std::mem::size_of::<KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK>() {
            println!("   mask blob of {} bytes is too short", blob.len());
            return;
        }
        let header = unsafe {
            blob.as_ptr()
                .cast::<KSCAMERA_METADATA_BACKGROUNDSEGMENTATIONMASK>()
                .read_unaligned()
        };
        let size = header.MaskResolution;
        if describe {
            println!(
                "   mask {}x{}, covers {:?}, person {:?}, {} bytes",
                size.cx,
                size.cy,
                header.MaskCoverageBoundingBox,
                header.ForegroundBoundingBox,
                blob.len()
            );
        }
        let (Ok(width), Ok(height)) = (u32::try_from(size.cx), u32::try_from(size.cy)) else {
            return;
        };
        let Some(cells) = blob[MASK_HEADER..].get(..width as usize * height as usize) else {
            println!("   mask data shorter than {width}x{height}");
            return;
        };
        image::GrayImage::from_raw(width, height, cells.to_vec())
            .expect("mask size")
            .save(path)
            .expect("mask png");
    }

    fn write_picture(path: &Path, nv12: &[u8], width: usize, height: usize) {
        if nv12.len() < width * height * 3 / 2 {
            return;
        }
        let mut picture = image::RgbImage::new(width as u32, height as u32);
        for (column, row, pixel) in picture.enumerate_pixels_mut() {
            let (column, row) = (column as usize, row as usize);
            let chroma = width * height + row / 2 * width + column / 2 * 2;
            let luma = 1.164 * (f32::from(nv12[row * width + column]) - 16.);
            let (blue, red) = (
                f32::from(nv12[chroma]) - 128.,
                f32::from(nv12[chroma + 1]) - 128.,
            );
            *pixel = image::Rgb([
                (luma + 1.793 * red).clamp(0., 255.) as u8,
                (luma - 0.213 * blue - 0.533 * red).clamp(0., 255.) as u8,
                (luma + 2.112 * blue).clamp(0., 255.) as u8,
            ]);
        }
        picture.save(path).expect("png");
    }
}
