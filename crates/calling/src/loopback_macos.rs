//! Computer sound on macOS: a Core Audio process tap of everything but this app, so the people in
//! the call do not hear themselves. macOS asks once for "System Audio Recording"; without a yes the
//! tap runs but is silent, and there is no way to tell that from a quiet computer.

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::mpsc;
use std::time::Duration;

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap,
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectPropertySelector, CATapDescription, kAudioAggregateDeviceIsPrivateKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey,
    kAudioHardwarePropertyTranslatePIDToProcessObject, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyScopeGlobal, kAudioObjectSystemObject, kAudioObjectUnknown,
    kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey, kAudioTapPropertyFormat,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
};
use objc2_core_foundation::CFDictionary;
use objc2_foundation::{
    NSArray, NSDictionary, NSNumber, NSOperatingSystemVersion, NSProcessInfo, NSString,
};

use crate::capture::Capture;
use crate::error::{Error, Result};
use crate::pcm::{Downmix, MonoResampler, SampleQueue};

/// The device that carries the tap. Private, but this app still finds it among its microphones.
pub(crate) const DEVICE_NAME: &str = "Rusty Teams computer sound";
const START_WAIT: Duration = Duration::from_millis(500);
const STOP_CHECK: Duration = Duration::from_millis(50);
const FORMAT_CHECK_EVERY: u32 = 20;

pub fn start_process_loopback(queue: SampleQueue) -> Result<Capture> {
    // The tap classes and functions are missing before 14.2, the app runs from 14.0.
    let taps = NSOperatingSystemVersion {
        majorVersion: 14,
        minorVersion: 2,
        patchVersion: 0,
    };
    if !NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(taps) {
        return Err(Error::Audio("computer sound needs macOS 14.2".into()));
    }
    let (ready_sender, ready) = mpsc::channel::<Result<()>>();
    let capture = Capture::spawn_detached("sound-tap", move |stop| {
        let mut tap = match Tap::start(queue.clone()) {
            Ok(tap) => {
                let _ = ready_sender.send(Ok(()));
                Some(tap)
            }
            Err(error) => match ready_sender.send(Err(error)) {
                Ok(()) => return,
                // Nobody waits any more, so it is tried again below.
                Err(late) => {
                    log::warn!("computer sound: {:?}", late.0.err());
                    None
                }
            },
        };
        let mut ticks = 0u32;
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(STOP_CHECK);
            ticks = ticks.wrapping_add(1);
            // Another output device can change the rate of the tap, a restart of Core Audio ends it.
            if ticks.is_multiple_of(FORMAT_CHECK_EVERY)
                && !tap.as_ref().is_some_and(Tap::is_current)
            {
                // The old one first: two taps would both fill the queue.
                drop(tap.take());
                tap = Tap::start(queue.clone()).ok();
            }
        }
    })
    .map_err(|error| Error::Audio(format!("sound tap thread: {error}")))?;
    // The caller is the loop of the call, and the first start waits for the answer to the permission
    // prompt. The share goes on meanwhile, and the sound joins it with the yes.
    match ready.recv_timeout(START_WAIT) {
        Ok(started) => started?,
        Err(mpsc::RecvTimeoutError::Timeout) => {}
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(Error::Audio("sound tap thread ended".into()));
        }
    }
    Ok(capture)
}

fn check(what: &str, status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Audio(format!("{what}: OSStatus {status}")))
    }
}

fn read_property<T: Default, Q>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    qualifier: Option<&Q>,
) -> Result<T> {
    let address = AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: every pointer is to a live local, and the sizes are those of their types.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            qualifier.map_or(0, |_| size_of::<Q>() as u32),
            qualifier.map_or(std::ptr::null(), |value| std::ptr::from_ref(value).cast()),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    check("audio property", status)?;
    Ok(value)
}

/// Core Audio's object for this process. An error without one: a tap that leaves nothing out would
/// send the call back to the people in it.
fn own_process() -> Result<AudioObjectID> {
    let pid = std::process::id() as i32;
    let object: AudioObjectID = read_property(
        kAudioObjectSystemObject as AudioObjectID,
        kAudioHardwarePropertyTranslatePIDToProcessObject,
        Some(&pid),
    )?;
    if object == kAudioObjectUnknown {
        return Err(Error::Audio("this app has no audio process object".into()));
    }
    Ok(object)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct TapFormat {
    rate: f64,
    channels: u32,
}

fn tap_format(tap: AudioObjectID) -> Result<TapFormat> {
    #[derive(Clone, Copy)]
    struct Format(AudioStreamBasicDescription);
    impl Default for Format {
        fn default() -> Self {
            Format(AudioStreamBasicDescription {
                mSampleRate: 0.0,
                mFormatID: 0,
                mFormatFlags: 0,
                mBytesPerPacket: 0,
                mFramesPerPacket: 0,
                mBytesPerFrame: 0,
                mChannelsPerFrame: 0,
                mBitsPerChannel: 0,
                mReserved: 0,
            })
        }
    }
    let Format(format) = read_property::<Format, ()>(tap, kAudioTapPropertyFormat, None)?;
    if format.mFormatFlags & kAudioFormatFlagIsFloat == 0
        || format.mBitsPerChannel != 32
        || format.mSampleRate < 1.0
    {
        return Err(Error::Audio("unexpected format of the sound tap".into()));
    }
    Ok(TapFormat {
        rate: format.mSampleRate,
        channels: format.mChannelsPerFrame,
    })
}

struct Sink {
    queue: SampleQueue,
    resampler: MonoResampler,
    converted: Vec<i16>,
}

impl Sink {
    fn new(queue: SampleQueue, rate: f64) -> Self {
        Sink {
            queue,
            resampler: MonoResampler::new(rate.round() as u32, Downmix::Average),
            converted: Vec::new(),
        }
    }

    fn take(&mut self, samples: &[f32], channels: usize) {
        self.converted.clear();
        self.resampler
            .convert(samples, channels, &mut self.converted);
        self.queue.push(&self.converted);
    }
}

/// Runs on Core Audio's thread. `client` is the `Sink` of the `Tap` that started it.
unsafe extern "C-unwind" fn on_sound(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: the list is valid for this call, and a mono tap gives one buffer of 32-bit floats
    // (checked in `tap_format`). `Tap::drop` frees the sink only after the proc is stopped.
    unsafe {
        let list = input.as_ref();
        if list.mNumberBuffers == 0 || list.mBuffers[0].mData.is_null() {
            return 0;
        }
        let buffer = &list.mBuffers[0];
        let samples = std::slice::from_raw_parts(
            buffer.mData.cast::<f32>(),
            buffer.mDataByteSize as usize / size_of::<f32>(),
        );
        (*client.cast::<Sink>()).take(samples, buffer.mNumberChannels as usize);
    }
    0
}

/// A running tap. Its parts are made one after another, and `drop` undoes those that exist.
struct Tap {
    tap: AudioObjectID,
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    sink: *mut Sink,
    format: TapFormat,
}

impl Tap {
    fn start(queue: SampleQueue) -> Result<Tap> {
        let own = NSNumber::new_u32(own_process()?);
        let excluded = NSArray::from_retained_slice(&[own]);
        // SAFETY: the array holds audio object ids, as the initializer wants.
        let description = unsafe {
            let description = CATapDescription::initMonoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &excluded,
            );
            description.setName(&NSString::from_str(DEVICE_NAME));
            description.setPrivate(true);
            description
        };
        let mut tap = kAudioObjectUnknown;
        // SAFETY: the description and the out pointer live through the call.
        check("create sound tap", unsafe {
            AudioHardwareCreateProcessTap(Some(&description), &mut tap)
        })?;
        let mut running = Tap {
            tap,
            device: kAudioObjectUnknown,
            proc_id: None,
            sink: std::ptr::null_mut(),
            format: TapFormat {
                rate: 0.0,
                channels: 0,
            },
        };
        running.format = tap_format(tap)?;
        // SAFETY: a plain getter.
        let tap_uid = unsafe { description.UUID() }.UUIDString();
        running.device = create_device(&tap_uid)?;
        running.sink = Box::into_raw(Box::new(Sink::new(queue, running.format.rate)));
        // SAFETY: the sink outlives the proc, see `drop`.
        check("create sound callback", unsafe {
            AudioDeviceCreateIOProcID(
                running.device,
                Some(on_sound),
                running.sink.cast(),
                NonNull::from(&mut running.proc_id),
            )
        })?;
        // SAFETY: the device and the proc were just made.
        check("start sound tap", unsafe {
            AudioDeviceStart(running.device, running.proc_id)
        })?;
        Ok(running)
    }

    fn is_current(&self) -> bool {
        tap_format(self.tap).is_ok_and(|format| format == self.format)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: each part is undone once, the proc before the sink it writes to.
        unsafe {
            if self.proc_id.is_some() {
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            if self.device != kAudioObjectUnknown {
                AudioHardwareDestroyAggregateDevice(self.device);
            }
            AudioHardwareDestroyProcessTap(self.tap);
            if !self.sink.is_null() {
                drop(Box::from_raw(self.sink));
            }
        }
    }
}

fn key(name: &CStr) -> Retained<NSString> {
    NSString::from_str(&name.to_string_lossy())
}

/// A private device that has the tap as its only input: a tap is read through a device.
fn create_device(tap_uid: &NSString) -> Result<AudioObjectID> {
    let yes = NSNumber::new_bool(true);
    let tap = NSDictionary::<NSString, AnyObject>::from_slices(
        &[
            &*key(kAudioSubTapUIDKey),
            &*key(kAudioSubTapDriftCompensationKey),
        ],
        &[tap_uid.as_ref(), yes.as_ref()],
    );
    let taps = NSArray::from_retained_slice(&[tap]);
    let name = NSString::from_str(DEVICE_NAME);
    let uid = NSString::from_str(&format!("app.rusty-teams.computer-sound.{tap_uid}"));
    let properties = NSDictionary::<NSString, AnyObject>::from_slices(
        &[
            &*key(kAudioAggregateDeviceNameKey),
            &*key(kAudioAggregateDeviceUIDKey),
            &*key(kAudioAggregateDeviceIsPrivateKey),
            &*key(kAudioAggregateDeviceTapAutoStartKey),
            &*key(kAudioAggregateDeviceTapListKey),
        ],
        &[
            name.as_ref(),
            uid.as_ref(),
            yes.as_ref(),
            yes.as_ref(),
            taps.as_ref(),
        ],
    );
    let mut device = kAudioObjectUnknown;
    // SAFETY: NSDictionary is toll-free bridged to CFDictionary, and it lives through the call.
    check("create sound device", unsafe {
        let properties = &*Retained::as_ptr(&properties).cast::<CFDictionary>();
        AudioHardwareCreateAggregateDevice(properties, NonNull::from(&mut device))
    })?;
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tapped_sound_reaches_the_queue_as_48_khz_mono() {
        let queue = SampleQueue::default();
        let mut sink = Sink::new(queue.clone(), 44_100.0);
        // 100 ms of stereo with the sound on one side.
        let stereo: Vec<f32> = (0..4_410).flat_map(|_| [0.5, 0.0]).collect();
        for block in stereo.chunks(1_024) {
            sink.take(block, 2);
        }
        let mut frames = 0;
        let mut last = Vec::new();
        while let Some(frame) = queue.next_frame() {
            frames += 1;
            last = frame;
        }
        assert!((9..=10).contains(&frames), "{frames} frames of 10 ms");
        let quarter = i32::from(i16::MAX) / 4;
        assert!(
            last.iter()
                .all(|&sample| (i32::from(sample) - quarter).abs() < 50),
            "{:?}",
            &last[..4]
        );
    }
}
