//! Computer sound on macOS: a Core Audio process tap of everything but this app, so the people in
//! the call do not hear themselves. macOS asks once for "System Audio Recording"; without a yes the
//! tap runs but is silent, and there is no way to tell that from a quiet computer.

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, mpsc};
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

use crate::capture::{Capture, StopSlot};
use crate::error::{Error, Result};
use crate::pcm::{Downmix, MonoResampler, SampleQueue};

/// The device that carries the tap. Private, but this app still finds it among its microphones.
pub(crate) const DEVICE_NAME: &str = "Rusty Teams computer sound";
const START_WAIT: Duration = Duration::from_millis(500);
const STOP_CHECK: Duration = Duration::from_millis(50);
const FORMAT_CHECK_EVERY: u32 = 20;

/// Held while Core Audio starts a tap, which can hang on the permission prompt.
static STARTING: Mutex<()> = Mutex::new(());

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
        let mut tap = match Tap::start(&queue, &stop) {
            Ok(tap) => {
                let _ = ready_sender.send(Ok(()));
                Some(tap)
            }
            Err(error) => match ready_sender.send(Err(error)) {
                Ok(()) => return,
                // Nobody waits any more, so it is tried again below.
                Err(late) => {
                    if !stop.load(Ordering::SeqCst) {
                        log::warn!("computer sound: {:?}", late.0.err());
                    }
                    None
                }
            },
        };
        let mut ticks = 0u32;
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(STOP_CHECK);
            ticks = ticks.wrapping_add(1);
            // Another output device can change the rate of the tap, a restart of Core Audio ends it.
            if ticks.is_multiple_of(FORMAT_CHECK_EVERY)
                && !tap.as_ref().is_some_and(Tap::is_current)
            {
                // The old one first: two taps would both fill the queue.
                drop(tap.take());
                tap = Tap::start(&queue, &stop).ok();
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

/// Waits until no other tap starts. A stopped share gives up its place, so restarting a share while
/// Core Audio hangs leaves no line of waiting threads.
fn wait_for_turn<'a>(starting: &'a Mutex<()>, stop: &AtomicBool) -> Result<MutexGuard<'a, ()>> {
    loop {
        check_running(stop)?;
        match starting.try_lock() {
            Ok(turn) => return Ok(turn),
            Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(STOP_CHECK),
        }
    }
}

fn check_running(stop: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::SeqCst) {
        return Err(Error::Audio("the share stopped before its sound".into()));
    }
    Ok(())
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
    stop: Arc<AtomicBool>,
    resampler: MonoResampler,
    converted: Vec<i16>,
}

impl Sink {
    fn new(queue: SampleQueue, stop: Arc<AtomicBool>, rate: f64) -> Self {
        Sink {
            queue,
            stop,
            resampler: MonoResampler::new(rate.round() as u32, Downmix::Average),
            converted: Vec::new(),
        }
    }

    fn take(&mut self, samples: &[f32], channels: usize) {
        if self.stop.load(Ordering::SeqCst) {
            return;
        }
        self.converted.clear();
        self.resampler
            .convert(samples, channels, &mut self.converted);
        self.queue.push(&self.converted);
    }
}

/// Runs on Core Audio's thread. `client` is the slot of the `Tap` that started it.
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
    // (checked in `tap_format`). The slot is never freed.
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
        (*client.cast::<StopSlot<Sink>>())
            .with(|sink| sink.take(samples, buffer.mNumberChannels as usize));
    }
    0
}

/// A running tap. Its parts are made one after another, and `drop` undoes those that exist.
struct Tap {
    tap: AudioObjectID,
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    /// Leaked: a stop from another thread does not wait for a callback that runs right then.
    sink: Option<&'static StopSlot<Sink>>,
    format: TapFormat,
}

impl Tap {
    fn start(queue: &SampleQueue, stop: &Arc<AtomicBool>) -> Result<Tap> {
        let _turn = wait_for_turn(&STARTING, stop)?;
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
            sink: None,
            format: TapFormat {
                rate: 0.0,
                channels: 0,
            },
        };
        running.format = tap_format(tap)?;
        // SAFETY: a plain getter.
        let tap_uid = unsafe { description.UUID() }.UUIDString();
        running.device = create_device(&tap_uid)?;
        check_running(stop)?;
        let sink: &'static StopSlot<Sink> = Box::leak(Box::new(StopSlot::new(Sink::new(
            queue.clone(),
            stop.clone(),
            running.format.rate,
        ))));
        running.sink = Some(sink);
        // SAFETY: the slot is never freed.
        check("create sound callback", unsafe {
            AudioDeviceCreateIOProcID(
                running.device,
                Some(on_sound),
                std::ptr::from_ref(sink).cast_mut().cast(),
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
        if let Some(sink) = self.sink {
            sink.release();
        }
        // SAFETY: each part is undone once, the proc before its device.
        let undone = unsafe {
            [
                self.proc_id
                    .map(|_| ("stop sound tap", AudioDeviceStop(self.device, self.proc_id))),
                self.proc_id.map(|_| {
                    (
                        "remove sound callback",
                        AudioDeviceDestroyIOProcID(self.device, self.proc_id),
                    )
                }),
                (self.device != kAudioObjectUnknown).then(|| {
                    (
                        "remove sound device",
                        AudioHardwareDestroyAggregateDevice(self.device),
                    )
                }),
                Some(("remove sound tap", AudioHardwareDestroyProcessTap(self.tap))),
            ]
        };
        for (what, status) in undone.into_iter().flatten() {
            if let Err(error) = check(what, status) {
                log::warn!("computer sound: {error}");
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
        let mut sink = Sink::new(queue.clone(), Arc::default(), 44_100.0);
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

    #[test]
    fn a_stopped_share_takes_no_more_sound() {
        let queue = SampleQueue::default();
        let stop = Arc::new(AtomicBool::new(false));
        let mut sink = Sink::new(queue.clone(), stop.clone(), 48_000.0);
        stop.store(true, Ordering::SeqCst);
        sink.take(&[0.5; 4_800], 1);
        assert!(queue.next_frame().is_none());
    }

    #[test]
    fn a_stopped_share_does_not_wait_for_a_start_that_hangs() {
        let starting = Mutex::new(());
        let stop = AtomicBool::new(false);
        let hanging = wait_for_turn(&starting, &stop).unwrap();
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| wait_for_turn(&starting, &stop).is_err());
            std::thread::sleep(STOP_CHECK * 2);
            assert!(!waiting.is_finished(), "one start at a time");
            stop.store(true, Ordering::SeqCst);
            assert!(waiting.join().unwrap());
        });
        drop(hanging);
        stop.store(false, Ordering::SeqCst);
        assert!(wait_for_turn(&starting, &stop).is_ok());
    }
}
